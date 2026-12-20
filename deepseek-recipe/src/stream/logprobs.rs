//! 输出 token 的 log probabilities（对数概率）数据与转换。
//!
//! 处理流程：
//! 1. 后端每个 token 返回 [`InferenceTokenLogprob`]（token ID 形式）；
//! 2. 通过 [`create_logprobs`] 结合分词器词表，将 token ID 转成对外的
//!    [`TokenLogprob`]/[`TopLogprob`]（含还原后的原始字节与可展示文本）；
//! 3. 字节级 BPE 词表中的“字节字符”（如 `Ġ`、`ä½`）需要反向映射回真实字节，
//!    该映射由 [`BYTES_BY_BYTE_LEVEL_CHAR`] 维护。

use std::collections::HashMap;
use std::sync::LazyLock;

use super::decoder::StreamTokenizer;

/// 后端返回的、单个生成 token 的 log probability 数据（token ID 形态）。
///
/// 这是推理引擎侧的原始格式：top 候选项仍用 token ID 表示，
/// 尚未经过词表还原；后续由 [`create_logprobs`] 转为可输出的 [`TokenLogprob`]。
#[derive(Debug, Clone, PartialEq)]
pub struct InferenceTokenLogprob {
    /// 实际生成 token 的对数概率。
    pub logprob: f32,
    /// 概率最高的若干个候选项，每项为 `(token ID, logprob)`。
    pub top_logprobs: Vec<(u32, f32)>,
}

/// 一个输出 token 的对数概率，按对外协议展示的格式存在。
///
/// 相比 [`InferenceTokenLogprob`]，这里已经把 token ID 解码为可读文本和原始字节，
/// 可以直接用于响应体中 outgoing 的 logprobs 字段。
#[derive(Debug, Clone, PartialEq)]
pub struct TokenLogprob {
    /// token 的可读文本。若该 token 的字节不是合法 UTF-8，
    /// 则以其字节的 `\xNN` 转义形式表示。
    pub token: String,
    /// token 的对数概率。
    pub logprob: f32,
    /// token 对应的原始字节。可能不是合法 UTF-8（此时见 [`token`](Self::token)）。
    pub bytes: Vec<u8>,
    /// 该位置上概率最高的若干候选项。
    pub top_logprobs: Vec<TopLogprob>,
}

/// 某个输出 token 位置上概率最高的候选项之一。
#[derive(Debug, Clone, PartialEq)]
pub struct TopLogprob {
    /// 候选项的可读文本（非合法 UTF-8 时同样用 `\xNN` 转义）。
    pub token: String,
    /// 候选项的对数概率。
    pub logprob: f32,
    /// 候选项对应的原始字节。
    pub bytes: Vec<u8>,
}

/// 字节级（byte-level）BPE 词表字符到其所代表字节的反向映射表。
///
/// GPT 风格字节级 BPE 为了把 256 个任意字节都变成可打印 Unicode 字符，
/// 会保留一部分可见字符映射到自身，用剩余字符依次表示其他字节。
/// 这里在首次访问时按与编码方一致的规则构造映射：
/// - 可直接作为字符的字节集合：`!`..=`~`、0xA1..=0xAC、0xAE..=0xFF；
/// - 剩余字节按升序依次映射到码位从 256 开始的 Unicode 字符；
/// - 最终得到“字符 → 原始字节”的反查表。
static BYTES_BY_BYTE_LEVEL_CHAR: LazyLock<HashMap<char, u8>> = LazyLock::new(|| {
    // 先收集可以直接用自身码位表示的可打印字节集合。
    let mut bytes: Vec<u8> = (b'!'..=b'~')
        .chain(0xA1..=0xAC)
        .chain(0xAE..=0xFF)
        .collect();
    // 对应的字符码位：可打印字节直接用自身值，其余随后补上 256+n 的码位。
    let mut chars: Vec<u32> = bytes.iter().map(|&byte| u32::from(byte)).collect();
    let mut next = 0;
    // 为不在上述集合中的剩余字节，依次分配 256、257... 的码位。
    for byte in 0..=255u8 {
        if !bytes.contains(&byte) {
            bytes.push(byte);
            chars.push(256 + next);
            next += 1;
        }
    }
    // 将码位与字节一一配对，构建 字符 -> 字节 的映射表。
    chars
        .into_iter()
        .zip(bytes)
        .map(|(ch, byte)| {
            (
                char::from_u32(ch).expect("byte-level characters are valid"),
                byte,
            )
        })
        .collect()
});

/// 将一个字节级词表 token 还原为 `(原始字节, 可读文本)`。
///
/// 规则：
/// - 若 token 的每个字符都在字节级字母表中，则把每个字符映射回它代表的字节，得到 token 的原始字节；
/// - 若存在字母表之外的字符（例如特殊 token），则无法按字节级规则还原，
///   直接将该 token 本身的 UTF-8 字节作为结果；
/// - 文本部分：原始字节能组成合法 UTF-8 时用其解码结果，否则用每个字节的 `\xNN` 转义拼成字符串。
fn byte_level_decode(vocab_token: &str) -> (Vec<u8>, String) {
    // 尝试逐字符映射为字节；只要有一个字符不在映射表中，`collect::<Option<_>>`
    // 就会返回 `None`，此时回退为使用该 token 自身的 UTF-8 字节。
    let bytes = vocab_token
        .chars()
        .map(|ch| BYTES_BY_BYTE_LEVEL_CHAR.get(&ch).copied())
        .collect::<Option<Vec<u8>>>()
        .unwrap_or_else(|| vocab_token.as_bytes().to_vec());
    // 原始字节若是合法 UTF-8 则直接展示为字符串，否则用 `\xNN` 转义展示。
    let token = match String::from_utf8(bytes.clone()) {
        Ok(token) => token,
        Err(_) => bytes.iter().map(|byte| format!("\\x{byte:02x}")).collect(),
    };
    (bytes, token)
}

/// 将 token ID 解码为 `(原始字节, 可读文本)`。
/// 若分词器中不存在该 ID（`id_to_token` 返回 `None`），则视作空 token。
fn decode_token(tokenizer: &dyn StreamTokenizer, token_id: u32) -> (Vec<u8>, String) {
    byte_level_decode(&tokenizer.id_to_token(token_id).unwrap_or_default())
}

/// 根据解码得到的 token ID 列表构造对外的 log probabilities。
///
/// 将引擎侧的 [`InferenceTokenLogprob`] 与对应的 `token_ids` 一一配对，
/// 用分词器将主 token 及其所有 top 候选都还原为 `(bytes, token)`，
/// 组装成可直接写入响应的 [`TokenLogprob`] 列表。
/// 两个切片会按较短者截断（`zip` 语义），调用方保证长度一致。
pub(super) fn create_logprobs(
    tokenizer: &dyn StreamTokenizer,
    token_ids: &[u32],
    logprobs: &[InferenceTokenLogprob],
) -> Vec<TokenLogprob> {
    token_ids
        .iter()
        .zip(logprobs)
        .map(|(&token_id, logprob)| {
            // 主 token：还原字节与文本。
            let (bytes, token) = decode_token(tokenizer, token_id);
            TokenLogprob {
                token,
                logprob: logprob.logprob,
                bytes,
                // 逐个还原 top 候选项的 token 字节与文本。
                top_logprobs: logprob
                    .top_logprobs
                    .iter()
                    .map(|&(token_id, logprob)| {
                        let (bytes, token) = decode_token(tokenizer, token_id);
                        TopLogprob {
                            token,
                            logprob,
                            bytes,
                        }
                    })
                    .collect(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_level_tokens_decode_to_their_bytes() {
        // `Ġ` stands for a space; `ä½` stands for the first two bytes of `你`.
        assert_eq!(
            byte_level_decode("Ġhi"),
            (b" hi".to_vec(), " hi".to_string())
        );
        assert_eq!(
            byte_level_decode("ä½"),
            (vec![0xe4, 0xbd], "\\xe4\\xbd".to_string())
        );
        // Characters outside the byte-level alphabet stand for themselves.
        assert_eq!(
            byte_level_decode("</think>"),
            (b"</think>".to_vec(), "</think>".to_string())
        );
        assert_eq!(
            byte_level_decode("<｜User｜>"),
            ("<｜User｜>".as_bytes().to_vec(), "<｜User｜>".to_string())
        );
    }
}
