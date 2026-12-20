//! Parse model output and turn it into protocol response chunks.

use std::sync::Arc;

pub use decoder::StreamTokenizer;
pub use inference::{
    CompletionUsage, FinishReason, InferenceChunk, InferenceFinishReason, PromptUsage,
};
pub use logprobs::{InferenceTokenLogprob, TokenLogprob, TopLogprob};
pub use output_parser::{ParsingOptions, ThinkingInitialStage};
pub use processor::StreamProcessor;

mod decoder;
mod inference;
mod logprobs;
mod output_parser;
mod processor;

/// An error that ends stream processing before normal completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamError {
    /// A `Token` or `Tokens` chunk arrived without an attached tokenizer.
    MissingTokenizer,
    /// The tokenizer failed to decode buffered token IDs.
    Decode {
        /// The tokenizer's failure message.
        detail: String,
    },
    /// A `Tokens` chunk carried a log probability count that differs from its
    /// token ID count.
    LogprobCountMismatch {
        /// Both counts.
        detail: String,
    },
}

impl std::fmt::Display for StreamError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingTokenizer => {
                formatter.write_str("token chunk received without a tokenizer")
            }
            Self::Decode { detail } => write!(formatter, "failed to decode token IDs: {detail}"),
            Self::LogprobCountMismatch { detail } => {
                write!(formatter, "invalid log probabilities: {detail}")
            }
        }
    }
}

impl std::error::Error for StreamError {}

/// 模型输出的已解析片段，尚未转换为协议响应 chunk。
///
/// 除非流以 [`StreamError`] 结束，[`StreamProcessor`] 会最先产出 `Start`、
/// 最后产出 `Finish`，且各只出现一次。一次工具调用依次产出
/// `ToolCallBegin`、`ToolCallNamed`，以及零个或多个
/// `ToolCallArgumentsDelta`；如果在工具调用中途被截断，该序列会提前结束。
///
/// `logprobs` 是内容所属已解码文本的 token 的 log probability。从同一段
/// 已解码文本拆分出的内容，会携带整段文本的 log probability。
#[derive(Debug, Clone, PartialEq)]
pub enum OutputChunk {
    /// 输出开始。
    Start {
        system_fingerprint: Option<String>,
        prompt_usage: PromptUsage,
    },
    /// 答案内容。
    Content {
        content: String,
        logprobs: Option<Arc<[TokenLogprob]>>,
    },
    /// 推理（思考）内容。
    Reasoning {
        content: String,
        logprobs: Option<Arc<[TokenLogprob]>>,
    },
    /// `invoke` 标签打开了一次工具调用，但工具名尚未完整。
    ToolCallBegin,
    /// 当前工具调用的工具名已完整，参数随后通过
    /// [`ToolCallArgumentsDelta`](Self::ToolCallArgumentsDelta) chunk 给出。
    ToolCallNamed { tool_name: String },
    /// 当前工具调用 JSON 参数的一个片段。
    ToolCallArgumentsDelta { arguments: String },
    /// 输出结束。
    Finish {
        finish_reason: FinishReason,
        /// 结束输出的匹配停用词。
        stop_sequence: Option<String>,
        completion_usage: CompletionUsage,
    },
}

/// Convert parsed output chunks into a protocol's response chunks.
///
/// An implementation can rely on the chunk order that [`OutputChunk`]
/// describes.
pub trait ChunkGenerator: Send + 'static {
    /// The protocol's response chunk, such as an SSE event.
    type Chunk;

    /// Produce zero or more protocol chunks for one parsed output chunk.
    fn generate(&mut self, chunk: OutputChunk) -> impl Future<Output = Vec<Self::Chunk>> + Send;
}
