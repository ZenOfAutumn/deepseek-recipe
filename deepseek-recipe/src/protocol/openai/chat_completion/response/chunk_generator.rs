use std::time::{SystemTime, UNIX_EPOCH};

use crate::protocol::tool_call_id::new_tool_call_id;
use crate::stream::{ChunkGenerator, OutputChunk, PromptUsage, TokenLogprob};

use super::schema::{
    ChatCompletionChunk, ChatCompletionChunkChoice, ChatCompletionFinishReason,
    ChatCompletionFunctionArgumentsDelta, ChatCompletionLogprobs, ChatCompletionMessageDelta,
    ChatCompletionResponseFunctionCall, ChatCompletionResponseToolCall, ChatCompletionRole,
    ChatCompletionTokenLogprob, ChatCompletionToolCallDelta, ChatCompletionToolCallType,
    ChatCompletionUsage, CHAT_COMPLETION_CHUNK_OBJECT,
};

/// 把输出 token 的 log probability 转换为协议中的条目列表。
fn token_logprobs(logprobs: &[TokenLogprob]) -> Vec<ChatCompletionTokenLogprob> {
    logprobs.iter().map(Into::into).collect()
}

/// 将解析后的模型输出转换为 OpenAI Chat Completions 流式 chunk 的生成器。
///
/// 调用方为一次推理提供有序的输出流（由 `StreamProcessor` 逐段调用
/// [`ChunkGenerator::generate`]）。工具调用的参数增量会跟随它所扩展的那个
/// 工具调用；生成器内部维护下一个工具调用的索引、思考内容累计值及用量元信息。
///
/// 由 [`ProtocolRequest::chunk_generator`](crate::request::ProtocolRequest::chunk_generator)
/// 创建（如 [`ChatCompletionRequest::chunk_generator`]）。
#[derive(Debug)]
pub struct ChatCompletionChunkGenerator {
    /// 响应 ID，写入每个 chunk 的 `id` 字段。
    response_id: String,
    /// 响应中上报的模型名。
    model: String,
    /// 响应创建时间（Unix 时间戳，秒）。
    created: u64,
    /// 是否处于思考模式，决定是否输出 `reasoning_content` 字段。
    thinking_mode: bool,
    /// 输出是否从思考内容开始（前缀续写且有内容时可能从答案开始）。
    starts_in_reasoning: bool,
    /// 是否在流末尾额外输出一个带 usage 的 chunk（`stream_options.include_usage`）。
    include_usage: bool,
    /// 下一个工具调用的索引，也等于已开启工具调用的数量。
    next_tool_call_index: u32,
    /// 已输出的思考内容累计，用于判断工具调用是否出现在空思考之后。
    reasoning_content: String,
    /// 从 `Start` 中保存的输入侧用量，用于构造最终 usage。
    prompt_usage: PromptUsage,
    /// 从 `Start` 中保存的系统指纹。
    system_fingerprint: Option<String>,
}

impl ChatCompletionChunkGenerator {
    /// 构造生成器：调用方提供唯一的响应 ID 与对外模型名。
    ///
    /// `include_usage` 控制是否在末尾额外发送 usage chunk；`thinking_mode`
    /// 控制是否输出思考相关内容。工具调用 ID 由每次响应的工具索引、随机字符
    /// 与校验和组合而成。
    pub(crate) fn new(
        response_id: String,
        model: String,
        include_usage: bool,
        thinking_mode: bool,
    ) -> Self {
        Self {
            response_id,
            model,
            created: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_secs())
                .unwrap_or(0),
            thinking_mode,
            // 默认与思考模式一致：思考模式从思考内容开始，否则从答案开始。
            starts_in_reasoning: thinking_mode,
            include_usage,
            next_tool_call_index: 0,
            reasoning_content: String::new(),
            prompt_usage: PromptUsage::default(),
            system_fingerprint: None,
        }
    }

    /// 设置输出是否从思考内容开始。带内容的前缀续写消息会从答案内容开始。
    /// 默认值等于思考模式。
    pub fn with_starts_in_reasoning(mut self, starts_in_reasoning: bool) -> Self {
        self.starts_in_reasoning = starts_in_reasoning;
        self
    }

    /// 根据给定的 delta、logprobs、结束原因与 usage 构造单个协议 chunk。
    ///
    /// 当 `include_usage` 为真时，始终在 chunk 中携带 `usage`（非结束 chunk
    /// 为 `null`，最后单独输出带用量的结束 chunk）；否则仅在传入 `usage` 时
    /// 携带（即合并到最后一个 chunk）。
    fn new_chunk(
        &self,
        delta: ChatCompletionMessageDelta,
        logprobs: Option<ChatCompletionLogprobs>,
        finish_reason: Option<ChatCompletionFinishReason>,
        usage: Option<ChatCompletionUsage>,
    ) -> Vec<ChatCompletionChunk> {
        // 开启 include_usage 时：非结束 chunk 的 usage 为 null，
        // 最后一个 chunk 携带实际上报的用量；否则只在传入 usage 时携带。
        let usage = if self.include_usage {
            Some(usage)
        } else {
            usage.map(Some)
        };
        vec![ChatCompletionChunk {
            id: self.response_id.clone(),
            object: CHAT_COMPLETION_CHUNK_OBJECT,
            created: self.created,
            model: self.model.clone(),
            system_fingerprint: self.system_fingerprint.clone(),
            choices: vec![ChatCompletionChunkChoice {
                index: 0,
                delta,
                logprobs,
                finish_reason,
            }],
            usage,
        }]
    }
}

impl ChunkGenerator for ChatCompletionChunkGenerator {
    type Chunk = ChatCompletionChunk;

    /// 把每个解析后的 [`OutputChunk`] 转换为 Chat Completions 的流式 chunk。
    async fn generate(&mut self, chunk: OutputChunk) -> Vec<Self::Chunk> {
        match chunk {
            OutputChunk::Start {
                system_fingerprint,
                prompt_usage,
            } => {
                // 开始：保存元信息，并发出首包 delta；根据是否从思考开始决定
                // content 与 reasoning_content 的初始空值/ null 值。
                self.prompt_usage = prompt_usage;
                self.system_fingerprint = system_fingerprint;
                let delta = ChatCompletionMessageDelta {
                    role: Some(ChatCompletionRole::Assistant),
                    // 从答案开始时，content 初始为空字符串；从思考开始时为 null。
                    content: if self.starts_in_reasoning {
                        Some(None)
                    } else {
                        Some(Some(String::new()))
                    },
                    // 从思考开始时，reasoning_content 初始为空字符串；否则在思考模式下为 null。
                    reasoning_content: if self.starts_in_reasoning {
                        Some(Some(String::new()))
                    } else {
                        self.thinking_mode.then_some(None)
                    },
                    tool_calls: None,
                };
                self.new_chunk(delta, None, None, None)
            }
            OutputChunk::Content { content, logprobs } => {
                // 答案内容增量；附带 content 侧的 logprobs（若有）。
                let delta = ChatCompletionMessageDelta {
                    content: Some(Some(content)),
                    // 思考模式下 answer 增量显式带 reasoning_content: null。
                    reasoning_content: self.thinking_mode.then_some(None),
                    ..Default::default()
                };
                let logprobs = logprobs.map(|logprobs| ChatCompletionLogprobs {
                    content: Some(token_logprobs(&logprobs)),
                    reasoning_content: None,
                });
                self.new_chunk(delta, logprobs, None, None)
            }
            OutputChunk::Reasoning { content, logprobs } => {
                // 思考内容增量：累计思考文本，并附带 reasoning_content 侧的 logprobs。
                self.reasoning_content.push_str(&content);
                let delta = ChatCompletionMessageDelta {
                    // 思考内容阶段 content 为 null。
                    content: Some(None),
                    reasoning_content: Some(Some(content)),
                    ..Default::default()
                };
                let logprobs = logprobs.map(|logprobs| ChatCompletionLogprobs {
                    content: None,
                    reasoning_content: Some(token_logprobs(&logprobs)),
                });
                self.new_chunk(delta, logprobs, None, None)
            }
            // 工具调用开始只是一个内部信号，不直接产出协议 chunk。
            OutputChunk::ToolCallBegin => vec![],
            OutputChunk::ToolCallNamed { tool_name } => {
                // 工具名确定：分配下一个索引并输出 Start 类型的 tool_calls delta，
                // 包含工具调用 ID、类型与空参数。
                let index = self.next_tool_call_index;
                self.next_tool_call_index += 1;
                // 思考模式下若还没有任何思考内容，则给工具调用 ID 打上特殊标记。
                let empty_thinking = self.thinking_mode && self.reasoning_content.is_empty();
                let delta = ChatCompletionMessageDelta {
                    tool_calls: Some(vec![ChatCompletionToolCallDelta::Start {
                        index,
                        call: ChatCompletionResponseToolCall {
                            id: new_tool_call_id(index as usize, empty_thinking),
                            r#type: ChatCompletionToolCallType::Function,
                            function: ChatCompletionResponseFunctionCall {
                                name: tool_name,
                                arguments: String::new(),
                            },
                        },
                    }]),
                    ..Default::default()
                };
                self.new_chunk(delta, None, None, None)
            }
            OutputChunk::ToolCallArgumentsDelta { arguments } => {
                // 工具调用参数增量：属于最近开启的工具调用（索引为已开启数量减一）；
                // 尚未开启任何工具调用时（参数没有归属索引）直接忽略。
                let Some(index) = self.next_tool_call_index.checked_sub(1) else {
                    return Vec::new();
                };
                let delta = ChatCompletionMessageDelta {
                    tool_calls: Some(vec![ChatCompletionToolCallDelta::Arguments {
                        index,
                        function: ChatCompletionFunctionArgumentsDelta { arguments },
                    }]),
                    ..Default::default()
                };
                self.new_chunk(delta, None, None, None)
            }
            OutputChunk::Finish {
                finish_reason,
                completion_usage,
                ..
            } => {
                // 结束：输出带结束原因与最终用量的 chunk；沿用 content 为空字符串
                // 的 delta（思考模式下 reasoning_content 为 null）。
                let delta = ChatCompletionMessageDelta {
                    content: Some(Some(String::new())),
                    reasoning_content: self.thinking_mode.then_some(None),
                    ..Default::default()
                };
                // 合并输入侧与输出侧用量，转换为协议 usage。
                let mut usage = ChatCompletionUsage::from((self.prompt_usage, completion_usage));
                // 非思考模式不输出 completion_tokens 明细。
                if !self.thinking_mode {
                    usage.completion_tokens_details = None;
                }
                self.new_chunk(delta, None, Some(finish_reason.into()), Some(usage))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::protocol::tool_call_id::is_empty_thinking_tool_call_id;
    use crate::stream::{CompletionUsage, FinishReason, TopLogprob};

    use super::*;

    /// 将 `OutputChunk` 转换成便于打印的 JSON 表示（`OutputChunk` 本身未实现
    /// `Serialize`）。
    fn output_chunk_json(chunk: &OutputChunk) -> serde_json::Value {
        let logprobs_json = |logprobs: &Option<std::sync::Arc<[TokenLogprob]>>| match logprobs {
            Some(logprobs) => serde_json::json!(logprobs
                .iter()
                .map(|logprob| serde_json::json!({
                    "token": logprob.token,
                    "logprob": logprob.logprob,
                    "bytes": logprob.bytes,
                    "top_logprobs": logprob
                        .top_logprobs
                        .iter()
                        .map(|top| serde_json::json!({
                            "token": top.token,
                            "logprob": top.logprob,
                            "bytes": top.bytes,
                        }))
                        .collect::<Vec<_>>(),
                }))
                .collect::<Vec<_>>()),
            None => serde_json::Value::Null,
        };
        match chunk {
            OutputChunk::Start {
                system_fingerprint,
                prompt_usage,
            } => serde_json::json!({
                "type": "Start",
                "system_fingerprint": system_fingerprint,
                "prompt_usage": {
                    "prompt_tokens": prompt_usage.prompt_tokens,
                    "prompt_cache_hit_tokens": prompt_usage.prompt_cache_hit_tokens,
                },
            }),
            OutputChunk::Content { content, logprobs } => serde_json::json!({
                "type": "Content",
                "content": content,
                "logprobs": logprobs_json(logprobs),
            }),
            OutputChunk::Reasoning { content, logprobs } => serde_json::json!({
                "type": "Reasoning",
                "content": content,
                "logprobs": logprobs_json(logprobs),
            }),
            OutputChunk::ToolCallBegin => serde_json::json!({ "type": "ToolCallBegin" }),
            OutputChunk::ToolCallNamed { tool_name } => serde_json::json!({
                "type": "ToolCallNamed",
                "tool_name": tool_name,
            }),
            OutputChunk::ToolCallArgumentsDelta { arguments } => serde_json::json!({
                "type": "ToolCallArgumentsDelta",
                "arguments": arguments,
            }),
            OutputChunk::Finish {
                finish_reason,
                stop_sequence,
                completion_usage,
            } => serde_json::json!({
                "type": "Finish",
                "finish_reason": format!("{finish_reason:?}"),
                "stop_sequence": stop_sequence,
                "completion_usage": {
                    "completion_tokens": completion_usage.completion_tokens,
                    "reasoning_tokens": completion_usage.reasoning_tokens,
                },
            }),
        }
    }

    /// 调用 `generate` 并以 JSON 格式打印转换前后的输入 `OutputChunk` 与输出
    /// chunks，配合 `--nocapture` 查看。
    async fn generate_and_print(
        generator: &mut ChatCompletionChunkGenerator,
        chunk: OutputChunk,
    ) -> Vec<ChatCompletionChunk> {
        println!(
            "== input ==\n{}",
            serde_json::to_string_pretty(&output_chunk_json(&chunk))
                .expect("the input chunk serializes")
        );
        let chunks = generator.generate(chunk).await;
        println!(
            "== output ==\n{}",
            serde_json::to_string_pretty(&chunks).expect("the output chunks serialize")
        );
        chunks
    }

    async fn first_tool_call_id(thinking_mode: bool, reasoning: Option<&str>) -> String {
        println!("thinking_mode = {thinking_mode}, reasoning = {reasoning:?}");
        let mut generator = ChatCompletionChunkGenerator::new(
            "response".to_string(),
            "model".to_string(),
            false,
            thinking_mode,
        );
        generate_and_print(
            &mut generator,
            OutputChunk::Start {
                system_fingerprint: None,
                prompt_usage: PromptUsage::default(),
            },
        )
        .await;
        if let Some(content) = reasoning {
            generate_and_print(
                &mut generator,
                OutputChunk::Reasoning {
                    content: content.to_string(),
                    logprobs: None,
                },
            )
            .await;
        }
        let chunks = generate_and_print(
            &mut generator,
            OutputChunk::ToolCallNamed {
                tool_name: "f".to_string(),
            },
        )
        .await;
        match chunks[0].choices[0].delta.tool_calls.as_deref() {
            Some([ChatCompletionToolCallDelta::Start { call, .. }]) => call.id.clone(),
            _ => panic!("expected a tool call start delta"),
        }
    }

    #[tokio::test]
    async fn tool_call_without_reasoning_is_marked_empty_thinking() {
        let id = first_tool_call_id(true, None).await;
        assert!(is_empty_thinking_tool_call_id(&id));
    }

    #[tokio::test]
    async fn tool_call_after_reasoning_is_not_marked() {
        let id = first_tool_call_id(true, Some("thinking")).await;
        assert!(!is_empty_thinking_tool_call_id(&id));
    }

    #[tokio::test]
    async fn non_thinking_tool_call_is_not_marked() {
        let id = first_tool_call_id(false, None).await;
        assert!(!is_empty_thinking_tool_call_id(&id));
    }

    fn new_generator(thinking_mode: bool, include_usage: bool) -> ChatCompletionChunkGenerator {
        ChatCompletionChunkGenerator::new(
            "response".to_string(),
            "model".to_string(),
            include_usage,
            thinking_mode,
        )
    }

    fn token_logprob() -> TokenLogprob {
        TokenLogprob {
            token: "Hello".to_string(),
            logprob: -0.5,
            bytes: b"Hello".to_vec(),
            top_logprobs: vec![TopLogprob {
                token: "Hello".to_string(),
                logprob: -0.5,
                bytes: b"Hello".to_vec(),
            }],
        }
    }

    #[tokio::test]
    async fn start_chunk_reflects_thinking_mode_and_starts_in_reasoning() {
        // 非思考模式：从答案开始，content 为空字符串，无 reasoning_content 字段。
        let mut plain = new_generator(false, false);
        let chunks = generate_and_print(
            &mut plain,
            OutputChunk::Start {
                system_fingerprint: Some("fp".to_string()),
                prompt_usage: PromptUsage {
                    prompt_tokens: 10,
                    prompt_cache_hit_tokens: 4,
                },
            },
        )
        .await;
        assert_eq!(chunks.len(), 1);
        let chunk = &chunks[0];
        assert_eq!(chunk.id, "response");
        assert_eq!(chunk.object, CHAT_COMPLETION_CHUNK_OBJECT);
        assert_eq!(chunk.model, "model");
        assert_eq!(chunk.system_fingerprint.as_deref(), Some("fp"));
        let delta = &chunk.choices[0].delta;
        assert!(matches!(delta.role, Some(ChatCompletionRole::Assistant)));
        assert_eq!(delta.content, Some(Some(String::new())));
        assert_eq!(delta.reasoning_content, None);
        assert!(delta.tool_calls.is_none());

        // 思考模式默认从思考开始：content 为 null，reasoning_content 为空字符串。
        let mut thinking = new_generator(true, false);
        let chunks = generate_and_print(
            &mut thinking,
            OutputChunk::Start {
                system_fingerprint: None,
                prompt_usage: PromptUsage::default(),
            },
        )
        .await;
        let delta = &chunks[0].choices[0].delta;
        assert_eq!(delta.content, Some(None));
        assert_eq!(delta.reasoning_content, Some(Some(String::new())));

        // 思考模式但从答案开始（前缀续写）：content 为空字符串，reasoning_content 为 null。
        let mut thinking_continuation = new_generator(true, false).with_starts_in_reasoning(false);
        let chunks = generate_and_print(
            &mut thinking_continuation,
            OutputChunk::Start {
                system_fingerprint: None,
                prompt_usage: PromptUsage::default(),
            },
        )
        .await;
        let delta = &chunks[0].choices[0].delta;
        assert_eq!(delta.content, Some(Some(String::new())));
        assert_eq!(delta.reasoning_content, Some(None));
    }

    #[tokio::test]
    async fn content_chunk_converts_content_logprobs() {
        let mut generator = new_generator(true, false);
        let chunks = generate_and_print(
            &mut generator,
            OutputChunk::Content {
                content: "Hello".to_string(),
                logprobs: Some(Arc::from(vec![token_logprob()])),
            },
        )
        .await;
        assert_eq!(chunks.len(), 1);
        let choice = &chunks[0].choices[0];
        assert_eq!(choice.delta.content, Some(Some("Hello".to_string())));
        assert_eq!(choice.delta.reasoning_content, Some(None));
        assert!(choice.delta.role.is_none());
        let logprobs = choice.logprobs.as_ref().expect("logprobs are present");
        assert!(logprobs.reasoning_content.is_none());
        let content = logprobs
            .content
            .as_ref()
            .expect("content logprobs are present");
        assert_eq!(content.len(), 1);
        assert_eq!(content[0].token, "Hello");
        assert_eq!(content[0].logprob, -0.5);
        assert_eq!(content[0].bytes, Some(b"Hello".to_vec()));
        assert_eq!(content[0].top_logprobs.len(), 1);
        assert_eq!(content[0].top_logprobs[0].token, "Hello");
        assert_eq!(content[0].top_logprobs[0].logprob, -0.5);
        assert_eq!(content[0].top_logprobs[0].bytes, Some(b"Hello".to_vec()));
    }

    #[tokio::test]
    async fn reasoning_chunk_converts_reasoning_logprobs_and_accumulates_content() {
        let mut generator = new_generator(true, false);
        let chunks = generate_and_print(
            &mut generator,
            OutputChunk::Reasoning {
                content: "think".to_string(),
                logprobs: Some(Arc::from(vec![token_logprob()])),
            },
        )
        .await;
        assert_eq!(chunks.len(), 1);
        let choice = &chunks[0].choices[0];
        assert_eq!(choice.delta.content, Some(None));
        assert_eq!(
            choice.delta.reasoning_content,
            Some(Some("think".to_string()))
        );
        let logprobs = choice.logprobs.as_ref().expect("logprobs are present");
        assert!(logprobs.content.is_none());
        assert_eq!(logprobs.reasoning_content.as_ref().map(Vec::len), Some(1));
        assert_eq!(generator.reasoning_content, "think");
    }

    #[tokio::test]
    async fn tool_call_chunks_use_increasing_indices_and_ignore_orphan_arguments() {
        let mut generator = new_generator(false, false);

        // ToolCallBegin 只是内部信号，不产出 chunk。
        let chunks = generate_and_print(&mut generator, OutputChunk::ToolCallBegin).await;
        assert!(chunks.is_empty());

        // 尚未开启任何工具调用时，参数增量被忽略。
        let chunks = generate_and_print(
            &mut generator,
            OutputChunk::ToolCallArgumentsDelta {
                arguments: "orphan".to_string(),
            },
        )
        .await;
        assert!(chunks.is_empty());

        // 每次 ToolCallNamed 分配递增的索引并输出 Start delta。
        for (expected_index, name) in ["f", "g"].into_iter().enumerate() {
            let chunks = generate_and_print(
                &mut generator,
                OutputChunk::ToolCallNamed {
                    tool_name: name.to_string(),
                },
            )
            .await;
            let tool_calls = chunks[0].choices[0]
                .delta
                .tool_calls
                .as_deref()
                .expect("tool calls are present");
            match &tool_calls[0] {
                ChatCompletionToolCallDelta::Start { index, call } => {
                    assert_eq!(*index, expected_index as u32);
                    assert!(matches!(call.r#type, ChatCompletionToolCallType::Function));
                    assert_eq!(call.function.name, name);
                    assert!(call.function.arguments.is_empty());
                    assert!(call
                        .id
                        .starts_with(&format!("call_{expected_index:02}_")));
                }
                _ => panic!("expected a start delta"),
            }
        }

        // 参数增量归属最近开启的工具调用（索引 1）。
        let chunks = generate_and_print(
            &mut generator,
            OutputChunk::ToolCallArgumentsDelta {
                arguments: "{\"a\":1}".to_string(),
            },
        )
        .await;
        let tool_calls = chunks[0].choices[0]
            .delta
            .tool_calls
            .as_deref()
            .expect("tool calls are present");
        match &tool_calls[0] {
            ChatCompletionToolCallDelta::Arguments { index, function } => {
                assert_eq!(*index, 1);
                assert_eq!(function.arguments, "{\"a\":1}");
            }
            _ => panic!("expected an arguments delta"),
        }
    }

    #[tokio::test]
    async fn finish_chunk_reports_usage_and_finish_reason_in_thinking_mode() {
        let mut generator = new_generator(true, false);
        generate_and_print(
            &mut generator,
            OutputChunk::Start {
                system_fingerprint: Some("fp".to_string()),
                prompt_usage: PromptUsage {
                    prompt_tokens: 10,
                    prompt_cache_hit_tokens: 4,
                },
            },
        )
        .await;
        let chunks = generate_and_print(
            &mut generator,
            OutputChunk::Finish {
                finish_reason: FinishReason::ToolCalls,
                stop_sequence: None,
                completion_usage: CompletionUsage {
                    completion_tokens: 7,
                    reasoning_tokens: Some(3),
                },
            },
        )
        .await;
        assert_eq!(chunks.len(), 1);
        let chunk = &chunks[0];
        let choice = &chunk.choices[0];
        assert_eq!(choice.delta.content, Some(Some(String::new())));
        assert_eq!(choice.delta.reasoning_content, Some(None));
        assert_eq!(
            choice.finish_reason,
            Some(ChatCompletionFinishReason::ToolCalls)
        );
        assert_eq!(chunk.system_fingerprint.as_deref(), Some("fp"));
        let usage = chunk
            .usage
            .as_ref()
            .expect("usage is present")
            .as_ref()
            .expect("usage is not null");
        assert_eq!(usage.prompt_tokens, 10);
        assert_eq!(usage.completion_tokens, 7);
        assert_eq!(usage.total_tokens, 17);
        assert_eq!(usage.prompt_cache_hit_tokens, 4);
        assert_eq!(usage.prompt_cache_miss_tokens, 6);
        assert_eq!(usage.prompt_tokens_details.cached_tokens, 4);
        assert_eq!(
            usage
                .completion_tokens_details
                .as_ref()
                .map(|details| details.reasoning_tokens),
            Some(3)
        );
    }

    #[tokio::test]
    async fn finish_chunk_in_non_thinking_mode_omits_completion_details() {
        let mut generator = new_generator(false, false);
        let chunks = generate_and_print(
            &mut generator,
            OutputChunk::Finish {
                finish_reason: FinishReason::Length,
                stop_sequence: None,
                completion_usage: CompletionUsage {
                    completion_tokens: 2,
                    reasoning_tokens: Some(1),
                },
            },
        )
        .await;
        let chunk = &chunks[0];
        assert_eq!(chunk.choices[0].delta.reasoning_content, None);
        assert_eq!(
            chunk.choices[0].finish_reason,
            Some(ChatCompletionFinishReason::Length)
        );
        let usage = chunk
            .usage
            .as_ref()
            .expect("usage is present")
            .as_ref()
            .expect("usage is not null");
        assert!(usage.completion_tokens_details.is_none());
    }

    #[tokio::test]
    async fn finish_reason_mapping_matches_protocol() {
        let cases = [
            (FinishReason::Stop, ChatCompletionFinishReason::Stop),
            (FinishReason::Length, ChatCompletionFinishReason::Length),
            (
                FinishReason::ToolCalls,
                ChatCompletionFinishReason::ToolCalls,
            ),
            (
                FinishReason::StopSequence,
                ChatCompletionFinishReason::Stop,
            ),
            (
                FinishReason::ContentFilter,
                ChatCompletionFinishReason::ContentFilter,
            ),
            (
                FinishReason::EndOfStream,
                ChatCompletionFinishReason::Stop,
            ),
        ];
        for (finish_reason, expected) in cases {
            let mut generator = new_generator(false, false);
            let chunks = generate_and_print(
                &mut generator,
                OutputChunk::Finish {
                    finish_reason,
                    stop_sequence: None,
                    completion_usage: CompletionUsage::default(),
                },
            )
            .await;
            assert_eq!(chunks[0].choices[0].finish_reason, Some(expected));
        }
    }

    #[tokio::test]
    async fn include_usage_emits_null_usage_before_finish() {
        let mut generator = new_generator(false, true);
        let start = generate_and_print(
            &mut generator,
            OutputChunk::Start {
                system_fingerprint: None,
                prompt_usage: PromptUsage::default(),
            },
        )
        .await;
        assert!(matches!(&start[0].usage, Some(None)));

        let content = generate_and_print(
            &mut generator,
            OutputChunk::Content {
                content: "hi".to_string(),
                logprobs: None,
            },
        )
        .await;
        assert!(matches!(&content[0].usage, Some(None)));

        let finish = generate_and_print(
            &mut generator,
            OutputChunk::Finish {
                finish_reason: FinishReason::Stop,
                stop_sequence: None,
                completion_usage: CompletionUsage::default(),
            },
        )
        .await;
        assert!(matches!(&finish[0].usage, Some(Some(_))));

        // 未开启 include_usage 时，非结束 chunk 不带 usage。
        let mut generator = new_generator(false, false);
        let start = generate_and_print(
            &mut generator,
            OutputChunk::Start {
                system_fingerprint: None,
                prompt_usage: PromptUsage::default(),
            },
        )
        .await;
        assert!(start[0].usage.is_none());
    }
}
