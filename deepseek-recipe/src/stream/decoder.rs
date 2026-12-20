//! 为流处理器将 token ID 序列解码为文本。
//!
//! 核心职责：
//! - 定义 [`StreamTokenizer`] 抽象（解码、词表查询、token 计数、特殊 token 判定）；
//! - 通过 [`StreamDecoder`] 缓冲 token ID，直到它们能解码为完整文本（字符可能跨多个 token），
//!   从而避免把一个多字节 UTF-8 字符切成乱码；
//! - 将特殊 token 作为独立片段解码并标记，便于输出解析器基于 token 粒度识别标记。

use std::sync::Arc;

use tokenizers::Tokenizer;

use super::logprobs::{create_logprobs, InferenceTokenLogprob, TokenLogprob};
use super::StreamError;

/// 当一个多 token 字符尚不完整时，解码会产生替换字符（U+FFFD）。
/// 以它结尾的解码文本会继续留在缓冲区中，直到后续 token ID 补全该字符；
/// 如果直到输入结束都没有补全，则这部分文本会被丢弃。
/// 注意：某个 token 本身解码就是 U+FFFD 时，也会被一并缓冲，
/// 因为它无法与"未完成字符产生的 U+FFFD"区分开。
const REPLACEMENT_CHARACTER: char = '\u{FFFD}';

/// 将 token ID 序列解码为文本的抽象接口。
///
/// `Tokenizer`（HuggingFace `tokenizers` 库类型）已实现本 trait；
/// 其他分词器实现也可以实现它，用以给流处理器提供解码能力。
///
/// # 实现方需满足的约定
///
/// - [`decode_ids`](Self::decode_ids) 必须在 `ids` 末尾存在不完整 UTF-8 序列时，
///   将其解码为 U+FFFD，从而让流处理器缓冲这些 token ID，等待字符补全。
/// - 当 `skip_special_tokens` 为 `false` 时，`decode_ids` 必须保留特殊 token 的文本，
///   因为输出解析需要识别它们。
/// - [`id_to_token`](Self::id_to_token) 必须返回字节级词表字符串（例如 `Ġhi`），
///   logprobs 依赖它还原 token 原始字节。
/// - [`is_special_token`](Self::is_special_token) 必须对新增词表中的每个 token ID 返回 `true`，
///   这样流处理器会把每个特殊 token 单独解码为一个片段，输出解析只在 token 上匹配标记，
///   而不会误匹配普通文本中拼写出相同字面量的内容。
pub trait StreamTokenizer: Send {
    /// 将 `ids` 解码为文本；`skip_special_tokens` 为 true 时跳过特殊 token。
    ///
    /// # 错误
    ///
    /// 无法解码时返回分词器的错误消息。
    fn decode_ids(&self, ids: &[u32], skip_special_tokens: bool) -> Result<String, String>;

    /// 返回 `id` 对应的词表字符串，用于 logprobs 计算。
    /// 默认实现返回 `None`，此时该 token 的 logprob 其 `token` 与 `bytes` 为空。
    fn id_to_token(&self, _id: u32) -> Option<String> {
        None
    }

    /// 返回 `text` 在不添加特殊 token 的情况下编码得到的 token 数，
    /// 用于统计推理（reasoning）内容的 token 数量。
    /// 默认实现返回 `None`，此时 `reasoning_tokens` 保持为 `None`。
    fn count_tokens(&self, _text: &str) -> Option<usize> {
        None
    }

    /// 返回 `id` 是否属于新增词表（如特殊 token）。
    /// 默认实现返回 `false`，此时输出解析会按字面拼写来匹配所有标记。
    fn is_special_token(&self, _id: u32) -> bool {
        false
    }
}

/// 为 HuggingFace `Tokenizer` 提供 [`StreamTokenizer`] 实现。
impl StreamTokenizer for Tokenizer {
    fn decode_ids(&self, ids: &[u32], skip_special_tokens: bool) -> Result<String, String> {
        self.decode(ids, skip_special_tokens)
            .map_err(|error| error.to_string())
    }

    fn id_to_token(&self, id: u32) -> Option<String> {
        // 通过 `Deref` 调用目标类型自身的固有方法：若写成 `self.id_to_token(id)`，
        // 会再次解析到这个 trait 方法，造成递归。
        (**self).id_to_token(id)
    }

    fn count_tokens(&self, text: &str) -> Option<usize> {
        self.encode_fast(text, false)
            .ok()
            .map(|encoding| encoding.len())
    }

    fn is_special_token(&self, id: u32) -> bool {
        self.get_added_vocabulary()
            .get_added_tokens_decoder()
            .contains_key(&id)
    }
}

/// 为 `Arc<T>` 提供透传实现，便于在多个流处理器之间共享同一个分词器。
impl<T> StreamTokenizer for Arc<T>
where
    T: StreamTokenizer + Sync,
{
    fn decode_ids(&self, ids: &[u32], skip_special_tokens: bool) -> Result<String, String> {
        (**self).decode_ids(ids, skip_special_tokens)
    }

    fn id_to_token(&self, id: u32) -> Option<String> {
        (**self).id_to_token(id)
    }

    fn count_tokens(&self, text: &str) -> Option<usize> {
        (**self).count_tokens(text)
    }

    fn is_special_token(&self, id: u32) -> bool {
        (**self).is_special_token(id)
    }
}

/// 从缓冲的 token ID 解码得到的一段文本片段。
#[derive(Debug)]
pub(super) struct DecodedText {
    /// 解码后的文本内容。
    pub content: String,
    /// 该段文本对应的 token ID 数量。
    pub token_count: usize,
    /// 这些 token ID 的 logprobs；仅当本次片段内每个 token ID 都提供了 logprob 时为 `Some`。
    pub logprobs: Option<Vec<TokenLogprob>>,
    /// 该段文本是否是一个特殊 token（作为独立片段解码）。
    pub is_special_token: bool,
}

/// 缓冲 token ID，直到它们可以解码为完整文本。
///
/// 因为一个字符可能由多个 token 拼成，所以不能每来一个 token 就立刻解码输出；
/// 本结构负责暂存尚未构成完整文本的 token ID（以及它们的 logprobs），
/// 等待后续 token 补齐后再输出。
pub(super) struct StreamDecoder {
    /// 底层分词器实现。
    tokenizer: Box<dyn StreamTokenizer>,
    /// 当前缓冲的 token ID。
    ids: Vec<u32>,
    /// 自上次成功解码以来所缓冲 token ID 的 logprobs；
    /// 只要其中某个 token ID 没有 logprob，就置为 `None`。
    logprobs: Option<Vec<InferenceTokenLogprob>>,
}

impl StreamDecoder {
    /// 使用给定的分词器创建一个空的流解码器。
    pub(super) fn new(tokenizer: Box<dyn StreamTokenizer>) -> Self {
        Self {
            tokenizer,
            ids: Vec::new(),
            logprobs: Some(Vec::new()),
        }
    }

    /// 返回底层分词器，用于统计推理内容的 token 数。
    pub(super) fn tokenizer(&self) -> &dyn StreamTokenizer {
        self.tokenizer.as_ref()
    }

    /// 缓冲一次后端输出的 token ID，增量解码为若干文本片段。
    ///
    /// 处理规则：
    /// - 普通 token 会累积在一起解码，只有文本完整时才输出；若多 token 字符尚未补全，
    ///   这些 token ID 会继续留在缓冲区，不产生任何片段。
    /// - 每个特殊 token（由 [`StreamTokenizer::is_special_token`] 判定）都会被解码为自己的片段：
    ///   先强制刷新它之前的普通 token（即使其文本以未完成字符结尾），再单独解码该特殊 token 并打上标记。
    /// - `logprobs` 若存在，则必须与 token ID 一一对应（长度相等）。
    ///
    /// # 错误
    ///
    /// - 当 logprobs 数量与 token ID 数量不一致时，在缓冲任何内容之前返回
    ///   [`StreamError::LogprobCountMismatch`]；
    /// - 分词器解码失败时返回 [`StreamError::Decode`]。
    pub(super) fn decode_incrementally(
        &mut self,
        token_ids: &[u32],
        logprobs: Option<Vec<InferenceTokenLogprob>>,
    ) -> Result<Vec<DecodedText>, StreamError> {
        // 先校验 logprobs 与 token ID 数量是否匹配，避免部分缓冲后才失败。
        if let Some(logprobs) = &logprobs
            && logprobs.len() != token_ids.len()
        {
            return Err(StreamError::LogprobCountMismatch {
                detail: format!(
                    "{} log probabilities for {} token IDs",
                    logprobs.len(),
                    token_ids.len()
                ),
            });
        }
        let mut logprobs = logprobs.map(Vec::into_iter);
        let mut pieces = Vec::new();
        for &id in token_ids {
            // 逐个取出与该 token ID 对应的 logprob（若存在）。
            let logprob = logprobs.as_mut().and_then(Iterator::next);
            if self.tokenizer.is_special_token(id) {
                // 遇到特殊 token：先强制刷新之前的普通 token，避免其与特殊 token 混在同一个片段。
                self.flush(true, false, &mut pieces)?;
                self.push_id(id, logprob);
                // 将特殊 token 作为独立片段解码并标记。
                self.flush(true, true, &mut pieces)?;
            } else {
                self.push_id(id, logprob);
            }
        }
        // 循环结束后做一次非强制刷新：只有当缓冲区文本完整时才输出。
        self.flush(false, false, &mut pieces)?;
        Ok(pieces)
    }

    /// 缓冲一个 token ID。
    /// 只要传入的 token ID 缺少 logprob，就会丢弃当前片段已缓冲的全部 logprobs，
    /// 保证"要么全有，要么全无"，避免输出残缺的 logprobs。
    fn push_id(&mut self, id: u32, logprob: Option<InferenceTokenLogprob>) {
        self.ids.push(id);
        match (&mut self.logprobs, logprob) {
            (Some(buffered), Some(logprob)) => buffered.push(logprob),
            _ => self.logprobs = None,
        }
    }

    /// 将当前缓冲的 token ID 解码为一个片段。
    ///
    /// 刷新策略：
    /// - `force == false`：若解码文本为空或以未完成字符（U+FFFD）结尾，则继续缓冲，暂不输出；
    /// - `force == true`：即使文本以未完成字符结尾也照常输出，仅当文本为空时才继续缓冲。
    ///
    /// 成功输出片段后会清空 token ID 与 logprobs 缓冲区。
    fn flush(
        &mut self,
        force: bool,
        is_special_token: bool,
        pieces: &mut Vec<DecodedText>,
    ) -> Result<(), StreamError> {
        if self.ids.is_empty() {
            return Ok(());
        }
        let content = self
            .tokenizer
            .decode_ids(&self.ids, false)
            .map_err(|detail| StreamError::Decode { detail })?;
        // 文本为空，或（非强制且）以未完成字符结尾时，继续保留在缓冲区。
        if content.is_empty() || (!force && content.ends_with(REPLACEMENT_CHARACTER)) {
            return Ok(());
        }
        // 取出并重置缓冲的 token ID。
        let ids = std::mem::take(&mut self.ids);
        // 取出并重置 logprobs；只有当所有 token ID 都有 logprob 时才生成 TokenLogprob 列表。
        let logprobs = self
            .logprobs
            .replace(Vec::new())
            .filter(|logprobs| !logprobs.is_empty())
            .map(|logprobs| create_logprobs(self.tokenizer.as_ref(), &ids, &logprobs));
        pieces.push(DecodedText {
            content,
            token_count: ids.len(),
            logprobs,
            is_special_token,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokenizer() -> Tokenizer {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../static/tokenizers/v41/tokenizer.json"
        );
        Tokenizer::from_file(path).expect("the V4.1 tokenizer loads")
    }

    fn encode(tokenizer: &Tokenizer, text: &str) -> Vec<u32> {
        tokenizer
            .encode(text, false)
            .expect("the text encodes")
            .get_ids()
            .to_vec()
    }

    fn special_token_id(tokenizer: &Tokenizer, token: &str) -> u32 {
        tokenizer
            .token_to_id(token)
            .expect("the special token exists")
    }

    fn decoder(tokenizer: Tokenizer) -> StreamDecoder {
        StreamDecoder::new(Box::new(tokenizer))
    }

    /// 打印一次 decode_incrementally 的输入 token ID 与输出片段，便于结合
    /// `--nocapture` 查看验证结果。
    fn print_result(case: &str, token_ids: &[u32], pieces: &[DecodedText]) {
        println!("== {case} ==");
        println!("token_ids: {token_ids:?}");
        println!("pieces: {pieces:#?}");
    }

    #[test]
    fn plain_tokens_are_decoded_together() {
        let tokenizer = tokenizer();
        let ids = encode(&tokenizer, "Hello world");
        assert_eq!(ids.len(), 2);
        let mut decoder = decoder(tokenizer);

        let pieces = decoder
            .decode_incrementally(&ids, None)
            .expect("decoding succeeds");
        print_result("plain_tokens_are_decoded_together", &ids, &pieces);
        assert_eq!(pieces.len(), 1);
        assert_eq!(pieces[0].content, "Hello world");
        assert_eq!(pieces[0].token_count, 2);
        assert_eq!(pieces[0].logprobs, None);
        assert!(!pieces[0].is_special_token);
    }

    #[test]
    fn incomplete_character_stays_buffered_until_complete() {
        let tokenizer = tokenizer();
        // V4.1 tokenizer 把 🤭（f0 9f a4 ad）拆成两个 token。
        let ids = encode(&tokenizer, "🤭");
        assert_eq!(ids.len(), 2);
        let mut decoder = decoder(tokenizer);

        // 第一个 token 只含字符的部分字节，暂不输出。
        let pieces = decoder
            .decode_incrementally(&ids[..1], None)
            .expect("decoding succeeds");
        print_result("incomplete_character: first token", &ids[..1], &pieces);
        assert!(pieces.is_empty());

        // 第二个 token 补全字符后，两个 token 一起解码输出。
        let pieces = decoder
            .decode_incrementally(&ids[1..], None)
            .expect("decoding succeeds");
        print_result("incomplete_character: second token", &ids[1..], &pieces);
        assert_eq!(pieces.len(), 1);
        assert_eq!(pieces[0].content, "🤭");
        assert_eq!(pieces[0].token_count, 2);
        assert!(!pieces[0].is_special_token);
    }

    #[test]
    fn special_token_is_decoded_as_its_own_marked_piece() {
        let tokenizer = tokenizer();
        let thinking_end = special_token_id(&tokenizer, "</think>");
        let mut ids = encode(&tokenizer, "think");
        ids.push(thinking_end);
        ids.extend(encode(&tokenizer, " answer"));
        let mut decoder = decoder(tokenizer);

        let pieces = decoder
            .decode_incrementally(&ids, None)
            .expect("decoding succeeds");
        print_result(
            "special_token_is_decoded_as_its_own_marked_piece",
            &ids,
            &pieces,
        );
        assert_eq!(pieces.len(), 3);
        assert_eq!(
            (pieces[0].content.as_str(), pieces[0].is_special_token),
            ("think", false)
        );
        assert_eq!(
            (pieces[1].content.as_str(), pieces[1].is_special_token),
            ("</think>", true)
        );
        assert_eq!(pieces[1].token_count, 1);
        assert_eq!(
            (pieces[2].content.as_str(), pieces[2].is_special_token),
            (" answer", false)
        );
    }

    #[test]
    fn incomplete_character_before_a_special_token_is_flushed() {
        let tokenizer = tokenizer();
        let thinking_end = special_token_id(&tokenizer, "</think>");
        let emoji = encode(&tokenizer, "🤭");
        assert!(emoji.len() > 1);
        let mut decoder = decoder(tokenizer);

        let pieces = decoder
            .decode_incrementally(&[emoji[0], thinking_end], None)
            .expect("decoding succeeds");
        print_result(
            "incomplete_character_before_a_special_token_is_flushed",
            &[emoji[0], thinking_end],
            &pieces,
        );
        assert_eq!(pieces.len(), 2);
        // 特殊 token 前的未完成字符被强制刷新为替换字符。
        assert_eq!(pieces[0].content, "\u{FFFD}");
        assert_eq!(pieces[0].token_count, 1);
        assert!(!pieces[0].is_special_token);
        assert_eq!(pieces[1].content, "</think>");
        assert!(pieces[1].is_special_token);
    }

    #[test]
    fn logprobs_are_converted_for_each_decoded_token() {
        let tokenizer = tokenizer();
        let ids = encode(&tokenizer, "Hello world");
        assert_eq!(ids.len(), 2);
        let (hello, world) = (ids[0], ids[1]);
        let logprobs = vec![
            InferenceTokenLogprob {
                logprob: -0.1,
                top_logprobs: vec![(hello, -0.1), (world, -2.0)],
            },
            InferenceTokenLogprob {
                logprob: -0.2,
                top_logprobs: vec![],
            },
        ];
        let mut decoder = decoder(tokenizer);

        let pieces = decoder
            .decode_incrementally(&ids, Some(logprobs))
            .expect("decoding succeeds");
        print_result("logprobs_are_converted_for_each_decoded_token", &ids, &pieces);
        assert_eq!(pieces.len(), 1);
        assert_eq!(pieces[0].token_count, 2);
        let logprobs = pieces[0].logprobs.as_ref().expect("logprobs are kept");
        assert_eq!(logprobs.len(), 2);
        assert_eq!(logprobs[0].token, "Hello");
        assert_eq!(logprobs[0].bytes, b"Hello");
        assert_eq!(logprobs[0].logprob, -0.1);
        assert_eq!(logprobs[1].token, " world");
        assert_eq!(logprobs[1].bytes, b" world");
        assert_eq!(logprobs[1].logprob, -0.2);
        assert_eq!(
            logprobs[0]
                .top_logprobs
                .iter()
                .map(|top| (top.token.as_str(), top.logprob))
                .collect::<Vec<_>>(),
            [("Hello", -0.1), (" world", -2.0)]
        );
    }

    #[test]
    fn logprob_count_mismatch_fails_before_buffering() {
        let tokenizer = tokenizer();
        let ids = encode(&tokenizer, "Hello world");
        assert_eq!(ids.len(), 2);
        let mut decoder = decoder(tokenizer);

        let error = decoder
            .decode_incrementally(
                &ids,
                Some(vec![InferenceTokenLogprob {
                    logprob: -0.1,
                    top_logprobs: vec![],
                }]),
            )
            .expect_err("the log probability count differs");
        println!(
            "== logprob_count_mismatch_fails_before_buffering ==\nerror: {error:?}"
        );
        assert_eq!(
            error,
            StreamError::LogprobCountMismatch {
                detail: "1 log probabilities for 2 token IDs".to_string(),
            }
        );

        // 校验失败时没有缓冲任何 token ID，后续仍能正常解码。
        let pieces = decoder
            .decode_incrementally(&ids, None)
            .expect("decoding succeeds");
        print_result("logprob_count_mismatch: after error", &ids, &pieces);
        assert_eq!(pieces.len(), 1);
        assert_eq!(pieces[0].content, "Hello world");
    }

    #[test]
    fn a_token_without_logprob_drops_the_buffered_logprobs() {
        let tokenizer = tokenizer();
        let ids = encode(&tokenizer, "🤭");
        assert_eq!(ids.len(), 2);
        let mut decoder = decoder(tokenizer);

        // 第一个 token 的部分字符被缓冲，同时记录了它的 logprob。
        let pieces = decoder
            .decode_incrementally(
                &ids[..1],
                Some(vec![InferenceTokenLogprob {
                    logprob: -0.1,
                    top_logprobs: vec![],
                }]),
            )
            .expect("decoding succeeds");
        print_result(
            "a_token_without_logprob: first token",
            &ids[..1],
            &pieces,
        );
        assert!(pieces.is_empty());

        // 第二个 token 没有 logprob，整个片段放弃 logprobs。
        let pieces = decoder
            .decode_incrementally(&ids[1..], None)
            .expect("decoding succeeds");
        print_result(
            "a_token_without_logprob: second token",
            &ids[1..],
            &pieces,
        );
        assert_eq!(pieces.len(), 1);
        assert_eq!(pieces[0].content, "🤭");
        assert_eq!(pieces[0].logprobs, None);
    }

    #[test]
    fn empty_input_produces_no_pieces() {
        let mut decoder = decoder(tokenizer());
        let pieces = decoder
            .decode_incrementally(&[], None)
            .expect("decoding succeeds");
        print_result("empty_input_produces_no_pieces", &[], &pieces);
        assert!(pieces.is_empty());
    }
}
