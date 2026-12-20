//! 工具调用 ID 的生成与检查。
//!
//! ID 格式：`call_{index:02}_` + 可选的 `ET_` 标记 + 20 个随机字母数字字符 + 4 位校验和。
//!
//! `ET_`（Empty Thinking）标记的含义：在思考模式下，如果模型本次完全没有产出推理
//! 内容，生成的工具调用 ID 会带上该标记。后续请求转换时可以借此区分两种情况：
//! - 模型确实没有输出 reasoning 内容的 assistant 轮次（带 `ET_`）；
//! - 历史 assistant 消息本身有 reasoning 内容，但本次请求将其省略了。
//! 两者否则在请求中看起来完全相同，无法区分。

use rand::distr::Alphanumeric;
use rand::Rng;
use xxhash_rust::xxh3::xxh3_64;

/// 计算不含校验和部分的 ID 的校验和：去掉下划线后做 XXH3-64 哈希，再对 10000 取模。
/// 取模结果在 0..10000，后续格式化为 4 位十进制（不足补前导零）。
fn tool_call_id_checksum(id_without_checksum: &str) -> u64 {
    let input: String = id_without_checksum
        .chars()
        .filter(|ch| *ch != '_')
        .collect();
    xxh3_64(input.as_bytes()) % 10000
}

/// 为第 `index` 次工具调用生成 ID；`empty_thinking` 为真时写入 `ET_` 标记。
pub(crate) fn new_tool_call_id(index: usize, empty_thinking: bool) -> String {
    // 生成 20 位随机字母数字串，避免 ID 可预测或被重复。
    let random_part: String = rand::rng()
        .sample_iter(&Alphanumeric)
        .take(20)
        .map(char::from)
        .collect();
    // 空思考标记：空思考轮次带 `ET_`，否则没有。
    let empty_thinking_mark = if empty_thinking { "ET_" } else { "" };
    // 拼接前缀、序号、可选标记与随机部分，并附加 4 位校验和。
    let id_without_checksum = format!("call_{index:02}_{empty_thinking_mark}{random_part}");
    let checksum = tool_call_id_checksum(&id_without_checksum);
    format!("{id_without_checksum}{checksum:04}")
}

/// 判断 `id` 是否带有空思考标记（`ET_`）。
///
/// 仅对 ASCII 字符的 `id` 做检查，支持两种形式：
/// - 标准形式（与 [`new_tool_call_id`] 产出一致）：字节偏移 8..11 为 `ET_`；
///   （前缀 `call_XX_` 共 8 字节，之后紧跟标记）
/// - 下划线被移除的兼容形式（如 `call00ET…`）：字节偏移 6..8 为 `ET`。
///
/// 非 ASCII ID（如外部传入的 `toolu_...`）直接返回 false。
pub(crate) fn is_empty_thinking_tool_call_id(id: &str) -> bool {
    id.is_ascii() && ((id.len() > 10 && &id[8..11] == "ET_") || (id.len() > 7 && &id[6..8] == "ET"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_ids_encode_the_empty_thinking_mark() {
        assert!(!is_empty_thinking_tool_call_id(&new_tool_call_id(0, false)));
        assert!(is_empty_thinking_tool_call_id(&new_tool_call_id(0, true)));
    }

    #[test]
    fn generated_ids_end_with_their_checksum() {
        let id = new_tool_call_id(3, true);
        assert_eq!(id.len(), 35);
        let (id_without_checksum, checksum) = id.split_at(id.len() - 4);
        assert_eq!(
            checksum,
            format!("{:04}", tool_call_id_checksum(id_without_checksum))
        );
        assert!(id.starts_with("call_03_ET_"));
    }

    #[test]
    fn foreign_ids_are_not_marked() {
        assert!(!is_empty_thinking_tool_call_id("toolu_123"));
        assert!(!is_empty_thinking_tool_call_id(""));
    }
}
