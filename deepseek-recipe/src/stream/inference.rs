use super::logprobs::InferenceTokenLogprob;

/// Prompt-side token counts supplied by the inference backend. Unspecified
/// counts default to zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PromptUsage {
    /// Total input tokens, including tokens read from the prompt cache.
    pub prompt_tokens: usize,
    /// Input tokens read from the prompt cache.
    pub prompt_cache_hit_tokens: usize,
}

/// Completion-side token counts accumulated by the stream processor from
/// `Text.token_count` and token IDs that decode into text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompletionUsage {
    /// Tokens accounted for by processed chunks, including discarded markup
    /// and the entire chunk containing a stop sequence that the processor
    /// matches. Undecoded trailing token IDs and chunks after the stop are
    /// excluded.
    pub completion_tokens: usize,
    /// Number of tokens the emitted reasoning content encodes to. Present in
    /// thinking mode when the processor has a tokenizer that counts tokens.
    pub reasoning_tokens: Option<usize>,
}

/// Text and metadata received from an inference backend.
#[derive(Debug)]
pub enum InferenceChunk {
    /// 模型产生输出之前上报的初始元信息：后端的 system fingerprint
    /// 以及 prompt 侧的 token 用量。
    ///
    /// 只有输出开始前收到的第一个 `Ready` 会提供元信息，之后的会被忽略。
    /// 处理器会在首个 `Ready`、首个输出片段、或（两者都未收到时）`Finish`
    /// 处发出流的 `Start` chunk。
    Ready {
        system_fingerprint: Option<String>,
        prompt_usage: PromptUsage,
    },
    /// 模型生成的已解码文本，不携带 token 边界。
    ///
    /// `content` 经解析后原样输出，`token_count` 累加到 completion usage。
    /// 由于该 chunk 没有 token 边界，`</think>` 和 DSML 等特殊标记只能按
    /// 字面拼写匹配；如需区分特殊 token，请使用 [`Self::Tokens`]。
    Text { content: String, token_count: usize },
    /// 后端某次输出的原始 token ID，由处理器的分词器统一解码。
    ///
    /// 每个特殊 token 会被单独解码成一段，因此 `</think>` 和 DSML 标签只有
    /// 作为特殊 token 时才会被识别，纯文本拼写不会被当作标记。产生文本的
    /// token ID 计入 completion token；输入结束时仍被缓冲的 token ID 既不产生
    /// 文本也不计入用量。`Tokens` chunk 需要处理器配置分词器，否则流会以
    /// [`StreamError::MissingTokenizer`] 失败。
    ///
    /// [`StreamError::MissingTokenizer`]: super::StreamError::MissingTokenizer
    ///
    /// `logprobs` 若存在，则每个 token ID 对应一项。开启
    /// [`InferenceOptions::logprobs`](crate::request::InferenceOptions::logprobs)
    /// 时需提供；解码出的文本会携带其 token 的 log probability。未提供
    /// log probability 的 token ID 解码出的文本不携带 logprobs。
    Tokens {
        token_ids: Vec<u32>,
        logprobs: Option<Vec<InferenceTokenLogprob>>,
    },
    /// 模型停止后上报的终止元信息：后端为何结束生成。
    ///
    /// 它会结束处理循环，之后处理器会冲刷解析器中缓冲的输出，并综合该原因、
    /// 已解析的工具调用以及匹配到的停用词得出最终的 [`FinishReason`]。
    /// 调用方仅在后端原因为 [`InferenceFinishReason::Length`] 时需要在 `Finish`
    /// 之前转发最后的 token ID，其他原因则应丢弃。
    Finish {
        finish_reason: InferenceFinishReason,
    },
}

/// 推理后端上报的结束原因，随 [`InferenceChunk::Finish`] 传入。
///
/// 该枚举只描述后端侧为何停下；处理器会结合已解析的工具调用和匹配到的停用词，
/// 再转换为对外上报的 [`FinishReason`]。
///
/// 当后端最后一次输出携带 token ID 时，调用方仅在该原因为 `Length` 时
/// 需要以 `Tokens` chunk 转发这些 token ID，其他原因下必须丢弃。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InferenceFinishReason {
    /// 模型正常停止。调用方也会将 prompt 超出上下文长度、结构化输出运行时错误
    /// 等情况上报为 `Stop`。
    Stop,
    /// 后端达到输出 token 上限。
    Length,
    /// 后端因内容过滤而停止输出。
    ContentFilter,
}

/// 协议 chunk 生成器上报的结束原因，由
/// [`StreamProcessor`](super::StreamProcessor) 综合后端的结束原因、解析出的
/// 工具调用以及匹配到的停用词推导而来。
///
/// 推导优先级：
/// 1. 匹配到停用词时为 [`Self::StopSequence`]；
/// 2. 否则以 `Finish` chunk 中的 [`InferenceFinishReason`] 为准：若为
///    [`InferenceFinishReason::Stop`] 且后端结束时刻已命名工具调用，则为
///    [`Self::ToolCalls`]；否则为 [`Self::Stop`]；
/// 3. `Length` 与 `ContentFilter` 分别直接映射为同名变体；
/// 4. 推理流结束但未收到 `Finish` chunk 时为 [`Self::EndOfStream`]。
///
/// 判断是否含有工具调用，以收到 `Finish` chunk 时的状态为准（
/// `had_tool_calls_at_finish`），之后冲刷解析器缓冲输出时即使再解析出工具调用，
/// 也不会把 `Stop` 变成 [`Self::ToolCalls`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishReason {
    /// 后端正常结束，且未解析出工具调用（对应后端 `Stop`，也包括 prompt
    /// 超出上下文长度或结构化输出运行时错误等被调用方上报为 `Stop` 的情况）。
    Stop,
    /// 后端达到输出 token 上限。
    Length,
    /// 后端停下时，输出中已包含解析出的工具调用（由后端 `Stop` 改写而来）。
    ToolCalls,
    /// 流处理器匹配到了调用方配置的停用词。此时后端结束原因不再影响结果，
    /// 匹配到的停用词会随 `Finish` chunk 的 `stop_sequence` 一起给出。
    StopSequence,
    /// 后端因内容过滤而停止输出。
    ContentFilter,
    /// 推理流在没有 `Finish` chunk 的情况下结束。
    EndOfStream,
}
