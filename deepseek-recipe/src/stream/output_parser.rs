//! 以增量方式识别模型输出中的思考内容、工具调用标记、JSON 输出与停用词。
//!
//! 解析器以字节为单位推进，内部按阶段（[`Stage`]）划分当前输出所处的上下文，
//! 每个阶段注册一组匹配分支（[`MatchBranches`]），用 KMP 算法增量匹配标记
//! （如 `</think>`、DSML 标签、JSON 围栏、停用词等）。未命中分支的字节按照
//! 当前阶段的默认动作产出 [`OutputActionSegment`]，由流处理器负责进一步
//! 翻译为 `OutputChunk`。
//!
//! 特殊 token 与普通 token 的区分：标记中的特殊 token 片段只匹配真正由特殊
//! token 解码出的文本（[`ChunkKind::SpecialToken`]），从而避免把普通 token
//! 拼出的 `</think>` 等字面量误判为标记。

use std::sync::Arc;

use deepseek_recipe_core::special_tokens::{default_special_tokens, SpecialToken, SpecialTokens};

/// JSON 输出围栏的开始标记：```` ```json ```` 加换行，或 ```` ``` ```` 加换行。
const JSON_FENCE_OPEN_MARKERS: [&str; 2] = ["```json\n", "```\n"];

/// 思考模式下解析开始时所处的阶段。
///
/// 通过 [`ParsingOptions::thinking_initial_stage`] 的 `Some(...)` 传入，同时
/// 也用于开启思考模式；解析器会根据该值决定初始的 `Stage`，从而确定开头
/// 一段输出应被识别为思考内容还是答案内容，以及是否保留开头的换行。
#[derive(Debug, Clone, Copy)]
pub enum ThinkingInitialStage {
    /// 开始新一轮 assistant 的思考内容：从 `Reasoning` 阶段起解析，并丢弃
    /// 思考内容开头的换行，直到遇到第一个非换行字节。
    ReasoningStart,
    /// 继续前缀续写（prefix continuation）中的思考内容：从 `Reasoning` 阶段
    /// 起解析，但保留开头的换行。
    ReasoningContinuation,
    /// 继续前缀续写中的答案内容（思考内容已结束）：直接从 `Content` 阶段起
    /// 解析，并保留开头的换行。
    ContentContinuation,
}

impl ThinkingInitialStage {
    /// 返回解析是否从思考内容开始；`ReasoningStart` 与
    /// `ReasoningContinuation` 返回 `true`，`ContentContinuation` 返回 `false`。
    pub fn starts_in_reasoning(&self) -> bool {
        matches!(self, Self::ReasoningStart | Self::ReasoningContinuation)
    }
}

/// 裸 JSON 的开始标记：以 `{` 或 `[` 作为首个字符。
const BARE_JSON_OPEN_MARKERS: [&str; 2] = ["{", "["];
/// JSON 输出围栏的结束标记：换行后跟 ```` ``` ````。
const JSON_FENCE_CLOSE_MARKER: &str = "\n```";

/// 解析推理输出的配置项。
///
/// 这些选项决定 `OutputParser` 从哪个阶段开始解析、识别哪些标记，以及如何
/// 将解析结果映射为答案、思考、工具调用或 JSON 输出。
#[derive(Debug, Clone)]
pub struct ParsingOptions {
    /// 是否解析模型特定的工具调用标记（DSML 的 `tool_calls` / `invoke` /
    /// `parameter` 标签）。默认开启。
    pub parse_tool_calls: bool,
    /// 是否直接从工具调用块内部开始解析，适用于 prompt 已经开启工具调用块的
    /// 场景（如强制工具选择）。该选项优先级高于
    /// [`thinking_initial_stage`](Self::thinking_initial_stage)。默认关闭。
    pub starts_in_tool_calls: bool,
    /// 是否识别 JSON 输出：以 ```` ```json ```` 或 ```` ``` ```` 加换行开头的
    /// 围栏代码块，或以首个 `{` / `[` 开始的裸 JSON。JSON 之外的文本会按
    /// 它跨过的每个源 chunk 转换为一个空格。此项不会校验 JSON 语法。
    /// 默认关闭。
    pub parse_json_output: bool,
    /// 思考模式下开始解析的阶段。
    ///
    /// - `None`：关闭思考模式，从答案内容开始解析并丢弃开头的换行；
    /// - `Some(_)`：开启思考模式，同时使流处理器统计并上报 `reasoning_tokens`。
    ///
    /// 默认 `None`。
    pub thinking_initial_stage: Option<ThinkingInitialStage>,
    /// 需要在答案内容和识别出的 JSON 输出中匹配的停用词序列。
    ///
    /// 思考内容、工具调用标记以及 JSON 输出两侧的文本不参与停用词匹配。
    /// 解析器在构造时会丢弃空字符串。默认为空。
    pub stop_sequences: Vec<String>,
    /// 用于识别思考结束 token 与工具调用标记的特殊 token 映射。
    /// 默认使用 [`default_special_tokens`]。
    pub special_tokens: Arc<dyn SpecialTokens>,
}

impl Default for ParsingOptions {
    fn default() -> Self {
        Self {
            parse_tool_calls: true,
            starts_in_tool_calls: false,
            parse_json_output: false,
            thinking_initial_stage: None,
            stop_sequences: Vec::new(),
            special_tokens: default_special_tokens(),
        }
    }
}

/// 模型输出片段的来源类型，决定标记中的特殊 token 片段能否与之匹配。
///
/// 标记（如 `</think>` 或 `<｜DSML｜invoke name="`）由普通片段与特殊 token 片段
/// 组成。模型用普通 token 拼写出特殊 token 的文本属于内容而非标记，因此特殊
/// token 片段只匹配已解码的特殊 token。没有 token 边界的文本无法区分二者，
/// 其标记仅按字面拼写匹配。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChunkKind {
    /// 无 token 边界的文本，如 [`InferenceChunk::Text`]：标记的每个片段都按
    /// 字面拼写匹配。
    ///
    /// [`InferenceChunk::Text`]: super::InferenceChunk::Text
    Text,
    /// 由普通 token 解码出的文本：只匹配标记中的普通片段。
    PlainTokens,
    /// 由单个特殊 token 解码出的文本：只匹配标记中的特殊 token 片段。
    SpecialToken,
}

/// 模型输出的增量解析器：每产出一段 [`OutputActionSegment`]，就把某个
/// [`OutputAction`] 分配给对应数量的输入字节。
///
/// 持有解析选项与当前阶段的状态机；调用方逐 chunk 调用 [`feed`](Self::feed)，
/// 在输入结束时调用 [`finish`](Self::finish) 冲刷剩余缓冲。
pub(super) struct OutputParser {
    options: ParsingOptions,
    state: State,
}

impl OutputParser {
    /// 根据选项构造解析器。
    ///
    /// 先丢弃空的停用词序列，再根据 `starts_in_tool_calls`、
    /// `thinking_initial_stage` 或缺省情况决定初始 [`Stage`]，并据此构建
    /// 初始 [`State`]。
    pub(super) fn new(mut options: ParsingOptions) -> Self {
        // 空的停用词序列会立即匹配，必须剔除。
        options
            .stop_sequences
            .retain(|sequence| !sequence.is_empty());
        // 初始阶段选择：工具调用优先级最高，其次是思考模式的初始阶段，
        // 否则视为普通答案内容并丢弃开头的换行。
        let stage = if options.starts_in_tool_calls {
            Stage::ToolCalls
        } else if let Some(initial_stage) = &options.thinking_initial_stage {
            match initial_stage {
                ThinkingInitialStage::ReasoningStart => Stage::Reasoning {
                    strips_leading_newlines: true,
                },
                ThinkingInitialStage::ReasoningContinuation => Stage::Reasoning {
                    strips_leading_newlines: false,
                },
                ThinkingInitialStage::ContentContinuation => Stage::Content {
                    strips_leading_newlines: false,
                },
            }
        } else {
            Stage::Content {
                strips_leading_newlines: true,
            }
        };
        let state = State::new(stage, &options);
        Self { options, state }
    }

    /// 解析下一个源 chunk，并保留尚未完成的标记前缀匹配供后续输入使用。
    /// `kind` 决定标记中的特殊 token 片段是否与当前 chunk 匹配。
    pub(super) fn feed(&mut self, content: &str, kind: ChunkKind) -> Vec<OutputActionSegment> {
        self.state.feed(content, kind, &self.options)
    }

    /// 输入结束时，为仍在缓冲中的字节产出最后一段动作（使用当前阶段对未匹配
    /// 文本的默认动作）。
    pub(super) fn finish(self) -> Vec<OutputActionSegment> {
        self.state.finish().1
    }
}

/// [`OutputAction::SkipInvalid`] 跳过的意外输出类型。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum InvalidTokenKind {
    /// 思考内容之外出现的思考结束 token。
    ExtraEndOfThinking,
    /// 停用词或工具调用块结束之后仍然出现的输出。
    ContentAfterFinished,
}

/// 解析器把 DSML 参数转换为 JSON 对象时，写入工具调用参数的固定标签。
///
/// 虽然 `StringOpen` 与 `StringClose` 写入的文本相同，它们仍必须是不同的动作：
/// 流处理器会合并相邻且动作相同的片段，并每个片段只写一次标签，因此空字符串值
/// 需要两个不同的动作才能产出前后两个引号。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum ArgumentsLabel {
    /// 第一个参数之前的 `{`。
    ObjectOpen,
    /// 后续每个参数之前的 `, `。
    ArgumentSeparator,
    /// 参数名与参数值之间的 `: `。
    KeyValueSeparator,
    /// 字符串值之前的 `"`。
    StringOpen,
    /// 字符串值之后的 `"`。
    StringClose,
}

impl ArgumentsLabel {
    /// 返回该标签对应的固定文本。
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::ObjectOpen => "{",
            Self::ArgumentSeparator => ", ",
            Self::KeyValueSeparator => ": ",
            Self::StringOpen | Self::StringClose => "\"",
        }
    }
}

/// 流处理器对一段输入字节执行的动作。
///
/// 解析器只负责判断每段字节应如何归属，具体输出成什么 chunk 由
/// `PendingOutput` 根据这些动作完成。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum OutputAction {
    /// 将字节作为答案内容输出。
    Content,
    /// 对 JSON 输出周围的文本，每个源 chunk 的字节输出一个空格。
    ToSpace,
    /// 跳过解析器已经消费的标记。
    Skip,
    /// 跳过指定类型的意外输出。
    SkipInvalid { kind: InvalidTokenKind },
    /// 将字节记录为匹配到的停用词。
    StopSequence,
    /// `invoke` 标签开启了一次工具调用。
    ToolCallBegin,
    /// 将字节追加到工具名。
    ToolName,
    /// 工具名已完整。
    ToolNameEnd,
    /// 向工具调用参数写入一个标签，每个片段只写一次。
    LabelToolCallArguments(ArgumentsLabel),
    /// 将字节写入工具调用参数；`is_string_value` 为真时按 JSON 字符串内容转义。
    ToolCallArgumentsText { is_string_value: bool },
    /// 用 `closing_text` 关闭工具调用参数，每个片段只写一次。
    ToolCallArgumentsEnd { closing_text: &'static str },
    /// 将字节作为思考内容输出。
    Reasoning,
    /// 将一个固定标签作为答案内容输出，每个片段只写一次，如裸 JSON 开头的 `{`。
    Label(&'static str),
}

/// 一个动作及其作用的输入字节数。
#[derive(Debug, Clone)]
pub(super) struct OutputActionSegment {
    pub(super) action: OutputAction,
    pub(super) byte_len: usize,
}

impl OutputActionSegment {
    pub(super) fn new(action: OutputAction, byte_len: usize) -> Self {
        Self { action, byte_len }
    }
}

/// 解析器当前所处的状态机的阶段。
///
/// 每个阶段决定了一组可匹配的标记（[`MatchBranches`]）、未匹配字节的默认动作
/// （`action_on_unmatched`），以及匹配到不同标记后转移到的下一阶段。
#[derive(Debug, Clone, Copy)]
enum Stage {
    /// 答案内容。`strips_leading_newlines` 为真时会注册一个分支，丢弃第一个
    /// 其他字节之前的换行。
    Content { strips_leading_newlines: bool },
    /// 位于 JSON 输出内部。
    Json,
    /// 位于 JSON 输出的结束围栏之后。
    AfterJson,
    /// 位于工具调用块内部、`invoke` 标签之间。
    ToolCalls,
    /// 位于 `invoke` 标签内，工具名尚未遇到结束引号。
    ToolName,
    /// 位于 `invoke` 标签内，等待 `parameter` 标签或结束标签。
    /// `is_first_argument` 在第一个参数写入前保持为真。
    ToolCallArguments { is_first_argument: bool },
    /// `parameter` 标签中被引号包裹的参数名。
    ToolCallArgumentName,
    /// `parameter` 标签的 `string="true|false">` 属性部分。
    ToolCallArgumentStringAttribute,
    /// `parameter` 标签的参数值。
    ToolCallArgumentValue { is_string_value: bool },
    /// 思考内容。`strips_leading_newlines` 的含义同 [`Stage::Content`]。
    Reasoning { strips_leading_newlines: bool },
    /// 已匹配停用词或到达工具调用块结尾，后续输出将被丢弃。
    Finished,
}

/// 一个匹配分支：当前的匹配状态、匹配成功后转移到的阶段，以及成功时产出的动作。
#[derive(Debug)]
struct MatchBranch {
    state: MatchState,
    next_stage: Stage,
    action_on_matched: ActionOnMatched,
}

/// 一个阶段的匹配分支列表，按优先级排序。
#[derive(Debug)]
struct MatchBranches(Vec<MatchBranch>);

impl MatchBranches {
    fn new() -> Self {
        Self(Vec::new())
    }
    /// 用任意匹配模式注册一个分支。
    fn add_branch(
        &mut self,
        pattern: MatchPattern,
        next_stage: Stage,
        action_on_matched: ActionOnMatched,
    ) {
        self.0.push(MatchBranch {
            state: pattern.new_state(),
            next_stage,
            action_on_matched,
        });
    }
    /// 用文本注册一个标记分支；每个字节都视为普通片段。
    fn add_literal_branch<T: ToString + ?Sized>(
        &mut self,
        marker: &T,
        next_stage: Stage,
        action_on_matched: ActionOnMatched,
    ) {
        self.add_branch(
            MatchPattern::Marker(plain_pattern(&marker.to_string())),
            next_stage,
            action_on_matched,
        );
    }
    /// 用普通片段与特殊 token 片段组成的标记注册一个分支。
    fn add_segmented_branch(
        &mut self,
        marker: &[Segment<'_>],
        next_stage: Stage,
        action_on_matched: ActionOnMatched,
    ) {
        self.add_branch(
            MatchPattern::Marker(pattern(marker)),
            next_stage,
            action_on_matched,
        );
    }
    /// 为 `markers` 中的每个文本标记各注册一个分支。
    fn add_literal_branches<T: ToString>(
        &mut self,
        markers: &[T],
        next_stage: Stage,
        action_on_matched: ActionOnMatched,
    ) {
        markers
            .iter()
            .for_each(|marker| self.add_literal_branch(marker, next_stage, action_on_matched));
    }
    /// 注册工具调用块的开始标记；它前面可以出现任意数量的换行。
    fn add_tool_calls_open_branch(&mut self, dsml_open_marker: &[Segment<'_>]) {
        self.add_branch(
            MatchPattern::NewlinesAndMarker(pattern(dsml_open_marker)),
            Stage::ToolCalls,
            ActionOnMatched::Skip,
        );
    }
}

/// 标记的一个组成部分：模板文本，或特殊 token 的拼写。
#[derive(Debug, Clone, Copy)]
enum Segment<'a> {
    Plain(&'a str),
    Special(&'a str),
}

/// 匹配器实际比较的标记形式：每个字节及其是否属于特殊 token 片段。
type Pattern = Vec<(u8, bool)>;

/// 将普通/特殊片段序列展开为逐字节的匹配模式。
fn pattern(segments: &[Segment<'_>]) -> Pattern {
    segments
        .iter()
        .flat_map(|segment| {
            let (text, is_special) = match segment {
                Segment::Plain(text) => (*text, false),
                Segment::Special(text) => (*text, true),
            };
            text.bytes().map(move |byte| (byte, is_special))
        })
        .collect()
}

/// 将纯文本标记转成全部字节均为普通片段的匹配模式。
fn plain_pattern(text: &str) -> Pattern {
    pattern(&[Segment::Plain(text)])
}

/// 判断 `kind` 类型的 chunk 中的 `byte` 是否与模式中的一个字节匹配。
///
/// 字节值必须相等，且特殊 token 标志需满足：
/// - [`ChunkKind::Text`]：不区分标志，总是匹配；
/// - [`ChunkKind::PlainTokens`]：只匹配普通片段；
/// - [`ChunkKind::SpecialToken`]：只匹配特殊 token 片段。
fn unit_matches((pattern_byte, is_special): (u8, bool), byte: u8, kind: ChunkKind) -> bool {
    pattern_byte == byte
        && match kind {
            ChunkKind::Text => true,
            ChunkKind::PlainTokens => !is_special,
            ChunkKind::SpecialToken => is_special,
        }
}

/// 某个阶段下的完整状态：当前阶段、该阶段的匹配分支及其未匹配动作，以及
/// 尚未分配到任何片段的缓冲字节数。
#[derive(Debug)]
struct State {
    stage: Stage,
    /// 当前阶段的所有匹配分支，按优先级排列：多个分支在同一字节同时匹配时，
    /// 先注册的分支优先。
    match_branches: MatchBranches,
    action_on_unmatched: ActionOnUnmatched,
    /// 已输入但尚未分配给任何片段的字节数（可能包含潜在标记的前缀）。
    buffered_len: usize,
}

/// 匹配成功时产出的动作。
type ActionOnMatched = OutputAction;
/// 未匹配到任何分支时字节所采取的动作。
type ActionOnUnmatched = OutputAction;

impl State {
    /// 为指定阶段构造状态：根据选项生成这一阶段的全部匹配分支和默认动作。
    fn new(stage: Stage, options: &ParsingOptions) -> Self {
        // 特殊 token 标记：DSML 开始/结束，以及思考结束 token。
        let dsml = options.special_tokens.token(SpecialToken::Dsml);
        // `<｜DSML｜`，用于开启工具调用块。
        let dsml_open_marker = [Segment::Plain("<"), Segment::Special(dsml)];
        // `</｜DSML｜`，用于关闭 invoke 或 parameter 标签。
        let dsml_close_marker = [Segment::Plain("</"), Segment::Special(dsml)];
        // 工具调用块的两种结束写法：`</｜DSML｜tool_calls>` 与 `</｜DSML｜ calls>`。
        let tool_calls_close_markers = [
            [
                Segment::Plain("</"),
                Segment::Special(dsml),
                Segment::Plain("tool_calls>"),
            ],
            [
                Segment::Plain("</"),
                Segment::Special(dsml),
                Segment::Plain(" calls>"),
            ],
        ];
        // 思考结束的特殊 token（如 `</think>`）。
        let thinking_end_marker = [Segment::Special(
            options.special_tokens.token(SpecialToken::ThinkingEnd),
        )];

        let mut match_branches = MatchBranches::new();
        // 便捷闭包：在每个需要匹配停用词的阶段注册停用词分支，命中后进入
        // Finished 阶段并产出 StopSequence 动作。
        let mut add_stop_sequence_branches = || {
            match_branches.add_literal_branches(
                &options.stop_sequences,
                Stage::Finished,
                ActionOnMatched::StopSequence,
            );
        };
        // 未命中任何标记的字节按阶段默认动作处理。
        let action_on_unmatched = match stage {
            Stage::Content {
                strips_leading_newlines,
            } => {
                if options.parse_json_output {
                    // 开启 JSON 识别时：先尝试匹配围栏开头（匹配后丢弃），
                    // 再尝试裸 JSON 开头（匹配后输出该字面标签并进入 Json 阶段）。
                    match_branches.add_literal_branches(
                        &JSON_FENCE_OPEN_MARKERS,
                        Stage::Json,
                        ActionOnMatched::Skip,
                    );
                    for marker in BARE_JSON_OPEN_MARKERS {
                        match_branches.add_literal_branch(
                            marker,
                            Stage::Json,
                            ActionOnMatched::Label(marker),
                        );
                    }
                } else {
                    // 未开启 JSON 识别时，在答案内容中匹配停用词。
                    add_stop_sequence_branches();
                }
                // 开启工具调用解析时，答案内容中的 DSML 开始标记开启工具调用块。
                if options.parse_tool_calls {
                    match_branches.add_tool_calls_open_branch(&dsml_open_marker);
                }
                // 需要丢弃开头换行时，注册一个只匹配首字节换行的分支，
                // 匹配后仍留在原阶段并继续清理后续换行。
                if strips_leading_newlines {
                    match_branches.add_branch(
                        MatchPattern::LeadingNewline,
                        Stage::Content {
                            strips_leading_newlines: true,
                        },
                        ActionOnMatched::Skip,
                    );
                }
                // 答案内容中额外的思考结束 token 属于非法输出，跳过并记下原因；
                // 匹配后不再丢弃换行。
                match_branches.add_segmented_branch(
                    &thinking_end_marker,
                    Stage::Content {
                        strips_leading_newlines: false,
                    },
                    ActionOnMatched::SkipInvalid {
                        kind: InvalidTokenKind::ExtraEndOfThinking,
                    },
                );
                // JSON 模式下的普通文本压缩为每个源 chunk 一个空格，
                // 否则作为答案内容输出。
                if options.parse_json_output {
                    ActionOnUnmatched::ToSpace
                } else {
                    ActionOnUnmatched::Content
                }
            }
            Stage::Json => {
                // JSON 内部可以匹配停用词提前结束，或遇到结束围栏进入 AfterJson；
                // 其余字节均属于 JSON 输出本身。
                add_stop_sequence_branches();
                match_branches.add_literal_branch(
                    JSON_FENCE_CLOSE_MARKER,
                    Stage::AfterJson,
                    ActionOnMatched::Skip,
                );
                ActionOnUnmatched::Content
            }
            Stage::AfterJson => {
                // JSON 围栏之后的文本不输出内容，仅保留每个源 chunk 一个空格；
                // 仍可再开启工具调用块。
                if options.parse_tool_calls {
                    match_branches.add_tool_calls_open_branch(&dsml_open_marker);
                }
                ActionOnUnmatched::ToSpace
            }
            Stage::ToolCalls => {
                // 工具调用块中，遇到 `invoke name="` 开启一次工具调用并进入工具名阶段。
                match_branches.add_literal_branch(
                    "invoke name=\"",
                    Stage::ToolName,
                    ActionOnMatched::ToolCallBegin,
                );
                // 遇到工具调用块结束标签则进入 Finished 阶段，后续输出丢弃。
                for marker in &tool_calls_close_markers {
                    match_branches.add_segmented_branch(
                        marker,
                        Stage::Finished,
                        ActionOnMatched::Skip,
                    );
                }
                // 标签之间的空白等其他字节一律跳过。
                ActionOnUnmatched::Skip
            }
            Stage::ToolName => {
                // 遇到结束引号则工具名完成，进入参数阶段（首个参数尚未写入）。
                match_branches.add_literal_branch(
                    "\"",
                    Stage::ToolCallArguments {
                        is_first_argument: true,
                    },
                    ActionOnMatched::ToolNameEnd,
                );
                // 其他字节均作为工具名内容。
                ActionOnUnmatched::ToolName
            }
            Stage::ToolCallArguments { is_first_argument } => {
                // 遇到 `parameter name=` 开启一个参数：首个参数先写 `{`，
                // 后续参数先写 `, `。
                match_branches.add_literal_branch(
                    "parameter name=",
                    Stage::ToolCallArgumentName,
                    if is_first_argument {
                        ActionOnMatched::LabelToolCallArguments(ArgumentsLabel::ObjectOpen)
                    } else {
                        ActionOnMatched::LabelToolCallArguments(ArgumentsLabel::ArgumentSeparator)
                    },
                );
                // 遇到 invoke 结束标签则关闭 JSON 对象：无参数时为 `{}`，
                // 有参数时为 `}`，并回到工具调用块阶段。
                match_branches.add_segmented_branch(
                    &dsml_close_marker,
                    Stage::ToolCalls,
                    if is_first_argument {
                        ActionOnMatched::ToolCallArgumentsEnd { closing_text: "{}" }
                    } else {
                        ActionOnMatched::ToolCallArgumentsEnd { closing_text: "}" }
                    },
                );
                ActionOnUnmatched::Skip
            }
            Stage::ToolCallArgumentName => {
                // 参数名后的空格开始字符串属性，同时写入键值分隔符 `: `。
                match_branches.add_literal_branch(
                    " ",
                    Stage::ToolCallArgumentStringAttribute,
                    ActionOnMatched::LabelToolCallArguments(ArgumentsLabel::KeyValueSeparator),
                );
                // 参数名字节本身不作为字符串值转义。
                ActionOnUnmatched::ToolCallArgumentsText {
                    is_string_value: false,
                }
            }
            Stage::ToolCallArgumentStringAttribute => {
                // `string="true">`：字符串类型参数，进入参数值前写入开引号。
                match_branches.add_literal_branch(
                    "true\">",
                    Stage::ToolCallArgumentValue {
                        is_string_value: true,
                    },
                    ActionOnMatched::LabelToolCallArguments(ArgumentsLabel::StringOpen),
                );
                // `string="false">`：非字符串类型参数，无额外标签。
                match_branches.add_literal_branch(
                    "false\">",
                    Stage::ToolCallArgumentValue {
                        is_string_value: false,
                    },
                    ActionOnMatched::Skip,
                );
                ActionOnUnmatched::Skip
            }
            Stage::ToolCallArgumentValue { is_string_value } => {
                // 遇到 parameter 结束标签：字符串值需补上闭引号，然后回到参数阶段
                // 且后续参数不再是首个参数。
                match_branches.add_segmented_branch(
                    &dsml_close_marker,
                    Stage::ToolCallArguments {
                        is_first_argument: false,
                    },
                    if is_string_value {
                        ActionOnMatched::LabelToolCallArguments(ArgumentsLabel::StringClose)
                    } else {
                        ActionOnMatched::Skip
                    },
                );
                // 参数值字节：根据类型决定是否按 JSON 字符串转义。
                ActionOnUnmatched::ToolCallArgumentsText { is_string_value }
            }
            Stage::Reasoning {
                strips_leading_newlines,
            } => {
                // 思考内容中也可能直接开启工具调用块。
                if options.parse_tool_calls {
                    match_branches.add_tool_calls_open_branch(&dsml_open_marker);
                }
                // 丢弃思考内容开头的换行（若有）。
                if strips_leading_newlines {
                    match_branches.add_branch(
                        MatchPattern::LeadingNewline,
                        Stage::Reasoning {
                            strips_leading_newlines,
                        },
                        ActionOnMatched::Skip,
                    );
                }
                // 匹配换行 + 思考结束 token（包含换行一起跳过），
                // 转入答案内容并丢弃开头的换行。
                match_branches.add_branch(
                    MatchPattern::NewlinesAndMarker(pattern(&thinking_end_marker)),
                    Stage::Content {
                        strips_leading_newlines: true,
                    },
                    ActionOnMatched::Skip,
                );
                // 其余字节均为思考内容。
                ActionOnUnmatched::Reasoning
            }
            // 已结束后再到来的任何输出均属无效，标记为 ContentAfterFinished 跳过。
            Stage::Finished => ActionOnUnmatched::SkipInvalid {
                kind: InvalidTokenKind::ContentAfterFinished,
            },
        };
        Self {
            stage,
            match_branches,
            action_on_unmatched,
            buffered_len: 0,
        }
    }

    /// 逐字节处理一个源 chunk，返回本次可以确定归属的动作片段。
    ///
    /// 未完成匹配的标记前缀会留在缓冲中，等待后续输入继续匹配。
    fn feed(
        &mut self,
        content: &str,
        kind: ChunkKind,
        options: &ParsingOptions,
    ) -> Vec<OutputActionSegment> {
        let mut output_actions = Vec::new();
        for byte in content.bytes() {
            // 新字节先计入缓冲。
            self.buffered_len += 1;
            // 按优先级依次推进每个分支的 KMP 匹配；首个完成的匹配生效。
            let mut matched_branch = None;
            for branch in self.match_branches.0.iter_mut() {
                if branch.state.feed(byte, kind) {
                    matched_branch = Some((
                        branch.state.matching_len(),
                        branch.next_stage,
                        branch.action_on_matched,
                    ));
                    break;
                }
            }
            if let Some((matching_len, next_stage, action_on_matched)) = matched_branch {
                // 匹配前的字节按当前阶段的未匹配动作处理。
                if matching_len < self.buffered_len {
                    output_actions.push(OutputActionSegment::new(
                        self.action_on_unmatched,
                        self.buffered_len - matching_len,
                    ));
                }
                // 匹配到的标记按成功动作处理，并切换到下一阶段的状态。
                if matching_len > 0 {
                    output_actions.push(OutputActionSegment::new(action_on_matched, matching_len));
                }
                *self = State::new(next_stage, options);
            }
        }
        // 所有字节处理完后，最长可能前缀以后的部分已经确定不可能匹配任何标记，
        // 可以立即产出；仅保留最长前缀对应的字节继续缓冲。
        let matching_len = self
            .match_branches
            .0
            .iter()
            .map(|branch| branch.state.matching_len())
            .max()
            .unwrap_or(0);
        if matching_len < self.buffered_len {
            output_actions.push(OutputActionSegment::new(
                self.action_on_unmatched,
                self.buffered_len - matching_len,
            ));
            self.buffered_len = matching_len;
        }
        output_actions
    }

    /// 输入结束时冲刷剩余缓冲：把所有尚未归属的字节按当前默认动作产出，
    /// 并返回最终的阶段与动作片段。
    fn finish(self) -> (Stage, Vec<OutputActionSegment>) {
        let mut output_actions = Vec::new();
        if self.buffered_len > 0 {
            output_actions.push(OutputActionSegment::new(
                self.action_on_unmatched,
                self.buffered_len,
            ));
        }

        (self.stage, output_actions)
    }
}

/// 一个匹配分支使用的模式类型。
enum MatchPattern {
    /// 一个固定标记。
    Marker(Pattern),
    /// 一个前面可以出现任意数量换行的标记；这些换行也属于匹配的一部分。
    NewlinesAndMarker(Pattern),
    /// 阶段首字节处的单个换行。
    LeadingNewline,
}

impl MatchPattern {
    /// 根据该模式创建初始匹配状态（包括 KMP 失败表）。
    fn new_state(self) -> MatchState {
        match self {
            Self::Marker(pattern) => {
                let kmp_table = kmp_table(&pattern);
                MatchState::Marker {
                    pattern,
                    kmp_table,
                    matched_len: 0,
                }
            }
            Self::NewlinesAndMarker(pattern) => {
                let kmp_table = kmp_table(&pattern);
                MatchState::NewlinesAndMarker {
                    pattern,
                    kmp_table,
                    matched_len: 0,
                    newline_count: 0,
                }
            }
            Self::LeadingNewline => MatchState::LeadingNewline {
                is_first_byte: true,
                matched: false,
            },
        }
    }
}

/// KMP 失败表：记录每个前缀末尾时可回退到的最长相等前后缀长度。
type KmpTable = Vec<usize>;

/// 构造 KMP 算法的失败表（前缀函数）。
fn kmp_table<T: PartialEq>(pattern: &[T]) -> KmpTable {
    let mut table = vec![0; pattern.len()];
    let mut len = 0;
    let mut i = 1;
    while i < pattern.len() {
        if pattern[i] == pattern[len] {
            // 当前字符可接在已匹配前缀之后。
            len += 1;
            table[i] = len;
            i += 1;
        } else if len != 0 {
            // 回退到更短的前缀候选。
            len = table[len - 1];
        } else {
            // 无可回退前缀，长度为 0。
            table[i] = 0;
            i += 1;
        }
    }
    table
}

/// 每个分支的匹配状态，与 [`MatchPattern`] 对应。
#[derive(Debug)]
enum MatchState {
    /// 固定标记的 KMP 匹配状态。
    Marker {
        pattern: Pattern,
        kmp_table: KmpTable,
        matched_len: usize,
    },
    /// 可带前导换行的标记的匹配状态：除标记的匹配长度外，还记录已匹配的
    /// 前导换行数。
    NewlinesAndMarker {
        pattern: Pattern,
        kmp_table: KmpTable,
        matched_len: usize,
        newline_count: usize,
    },
    /// 只检查阶段首字节是否为换行。
    LeadingNewline {
        is_first_byte: bool,
        matched: bool,
    },
}

/// 将 `pattern` 的 KMP 匹配推进一个字节（该字节来自 `kind` 类型的 chunk）。
///
/// 失败表比较的是“字节 + 特殊 token 标志”，而 [`ChunkKind::Text`] 的字节
/// 无论标志如何都能匹配模式字节。本解析器的标记不存在“边界处标志与模式开头
/// 不同”的情况，因此该失败表对文本 chunk 仍然有效。
fn kmp_next(
    pattern: &[(u8, bool)],
    kmp_table: &[usize],
    mut matched_len: usize,
    byte: u8,
    kind: ChunkKind,
) -> usize {
    let matches = |matched_len: usize| {
        pattern
            .get(matched_len)
            .is_some_and(|&unit| unit_matches(unit, byte, kind))
    };
    // 不匹配时沿失败表回退，直到可以匹配或回到起点。
    while matched_len > 0 && !matches(matched_len) {
        matched_len = kmp_table[matched_len - 1];
    }
    // 匹配则已匹配长度加一。
    if matches(matched_len) {
        matched_len += 1;
    }
    matched_len
}

impl MatchState {
    /// 推进一个字节的匹配，返回是否已完整匹配成功。
    fn feed(&mut self, byte: u8, kind: ChunkKind) -> bool {
        match self {
            MatchState::Marker {
                pattern,
                kmp_table,
                matched_len,
            } => {
                *matched_len = kmp_next(pattern, kmp_table, *matched_len, byte, kind);
                *matched_len == pattern.len()
            }
            MatchState::NewlinesAndMarker {
                pattern,
                kmp_table,
                matched_len,
                newline_count,
            } => {
                // 标记尚未开始匹配时，换行计入前导换行数。否则推进标记匹配；
                // 若匹配长度因回退而减小，之前计的前导换行也失效。
                if *matched_len == 0 && byte == b'\n' {
                    *newline_count += 1;
                } else {
                    let next = kmp_next(pattern, kmp_table, *matched_len, byte, kind);
                    if next <= *matched_len {
                        *newline_count = 0
                    }
                    *matched_len = next;
                }
                *matched_len == pattern.len()
            }
            MatchState::LeadingNewline {
                is_first_byte,
                matched,
            } => {
                // 只检查第一阶段的首字节是否为换行，之后的字节一律不匹配。
                if *is_first_byte {
                    *matched = byte == b'\n';
                }
                *is_first_byte = false;
                *matched
            }
        }
    }
    /// 返回当前已匹配（或作为潜在前缀保留）的字节数。
    fn matching_len(&self) -> usize {
        match self {
            MatchState::Marker { matched_len, .. } => *matched_len,
            MatchState::NewlinesAndMarker {
                matched_len,
                newline_count,
                ..
            } => *matched_len + *newline_count,
            MatchState::LeadingNewline { matched, .. } => {
                if *matched {
                    1
                } else {
                    0
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use deepseek_recipe_core::special_tokens::SpecialTokensMap;

    use super::*;

    fn custom_options() -> ParsingOptions {
        ParsingOptions {
            thinking_initial_stage: Some(ThinkingInitialStage::ReasoningStart),
            special_tokens: Arc::new(SpecialTokensMap {
                thinking_end: "<\\end>".to_string(),
                dsml: "!DSML!".to_string(),
                ..SpecialTokensMap::default()
            }),
            ..ParsingOptions::default()
        }
    }

    fn actions(options: ParsingOptions, text: &str) -> Vec<OutputAction> {
        let mut parser = OutputParser::new(options);
        parser
            .feed(text, ChunkKind::Text)
            .into_iter()
            .map(|segment| segment.action)
            .collect()
    }

    #[test]
    fn custom_reasoning_end_label_ends_reasoning() {
        let actions = actions(custom_options(), "reasoning<\\end>answer");
        assert!(actions.contains(&OutputAction::Reasoning));
        assert!(actions.contains(&OutputAction::Content));
        assert!(!actions.contains(&OutputAction::SkipInvalid {
            kind: InvalidTokenKind::ExtraEndOfThinking
        }));
    }

    #[test]
    fn default_reasoning_end_label_is_not_recognized_after_override() {
        let actions = actions(custom_options(), "</think>answer");
        assert!(actions.contains(&OutputAction::Reasoning));
        assert!(!actions.contains(&OutputAction::Content));
    }

    #[test]
    fn custom_dsml_label_enters_tool_call_parsing() {
        let actions = actions(custom_options(), "<!DSML!invoke name=\"f\"");
        assert!(actions.contains(&OutputAction::ToolCallBegin));
    }

    #[test]
    fn default_dsml_label_is_not_recognized_after_override() {
        let actions = actions(custom_options(), "<｜DSML｜invoke name=\"f\"");
        assert!(!actions.contains(&OutputAction::ToolCallBegin));
    }
}
