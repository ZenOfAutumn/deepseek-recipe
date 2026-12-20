//! Protocol response construction and chunk accumulation.

use serde::Serialize;

use crate::stream::ChunkGenerator;

/// 协议响应：既可流式产出 chunk，也可将这些 chunk 累加为完整响应对象。
///
/// 它对应 [`ProtocolRequest`](crate::request::ProtocolRequest) 的
/// `Response` 关联类型。实现者需定义本协议的 chunk 生成器类型，并通过
/// [`Accumulate`] 实现把逐个到达的 chunk 合并成完整响应（续接
/// `StreamProcessor` 产出的流式内容）；同时可按需提供 SSE 事件名与结束标记。
pub trait ProtocolResponse:
    'static + Send + Serialize + Accumulate<<Self::ChunkGenerator as ChunkGenerator>::Chunk>
{
    /// 本协议响应 chunk 的生成器。
    type ChunkGenerator: ChunkGenerator;

    /// 使用调用方提供的标识与输入 token 用量构造一个响应对象。
    ///
    /// `id` 为响应 ID，`model` 为响应中上报的模型名，`created` 为 Unix
    /// 时间戳（秒），`prompt_tokens` 与 `prompt_cache_hit_tokens` 为输入侧
    /// token 用量及其缓存命中数。
    fn new(
        id: String,
        model: String,
        created: u64,
        prompt_tokens: usize,
        prompt_cache_hit_tokens: usize,
    ) -> Self;

    /// 返回 `chunk` 对应的 SSE 事件名；返回 `None` 表示该 SSE 数据事件不带事件名。
    fn sse_event_name(
        _chunk: &<Self::ChunkGenerator as ChunkGenerator>::Chunk,
    ) -> Option<&'static str> {
        None
    }

    /// 若本协议以一条结束消息收尾（如 `[DONE]`），返回该消息的数据；
    /// 默认返回 `None`，表示没有结束消息。
    fn sse_done_data() -> Option<String> {
        None
    }
}

/// Accumulate an incremental update into an existing value.
///
/// The caller must apply updates in arrival order.
pub trait Accumulate<D> {
    /// Apply one update.
    fn accumulate(&mut self, delta: D);
}

/// `None` leaves the value unchanged; `Some` accumulates into an existing value
/// or sets an absent one.
impl<T> Accumulate<Option<T>> for Option<T>
where
    T: Accumulate<T>,
{
    fn accumulate(&mut self, delta: Option<T>) {
        let Some(delta) = delta else {
            return;
        };
        if let Some(inner) = self {
            inner.accumulate(delta);
        } else {
            *self = Some(delta);
        }
    }
}

impl<T> Accumulate<Vec<T>> for Vec<T> {
    fn accumulate(&mut self, delta: Vec<T>) {
        self.extend(delta);
    }
}

impl Accumulate<String> for String {
    fn accumulate(&mut self, delta: String) {
        self.push_str(&delta);
    }
}

impl Accumulate<&str> for String {
    fn accumulate(&mut self, delta: &str) {
        self.push_str(delta);
    }
}
