//! 事件定义模块
//!
//! 定义 webhook 事件的结构体和数据格式

use chrono::Utc;
use serde::Serialize;
use utoipa::ToSchema;

/// Webhook 事件结构体
///
/// 表示一个要发送到外部系统的事件通知
///
/// # Fields
/// * `event` - 事件名称（如 "server.start", "stream.publish"）
/// * `server_id` - 发送事件的服务器唯一标识
/// * `timestamp` - 事件发生时间（Unix 时间戳，秒）
/// * `stream_id` - 关联的流 ID（可选）
/// * `data` - 事件附加数据
/// * `signature` - HMAC-SHA256 签名，用于接收方验证事件真实性
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Event {
    /// 事件名称
    pub event: String,
    /// 服务器唯一标识
    pub server_id: String,
    /// 事件时间戳（Unix 秒）
    pub timestamp: i64,
    /// 关联的流 ID（如 "live/main"）
    pub stream_id: Option<String>,
    /// 事件附加数据
    pub data: EventData,
    /// HMAC-SHA256 签名
    pub signature: String,
}

/// 事件数据
///
/// 携带事件的附加信息
///
/// # Fields
/// * `publisher` - 发布者标识
/// * `online` - 在线观众数量
#[derive(Debug, Clone, Serialize, Default, ToSchema)]
pub struct EventData {
    /// 发布者标识（如 "rtmp-publisher-1935"）
    pub publisher: Option<String>,
    /// 当前在线观众数
    pub online: Option<usize>,
}

impl Event {
    /// 创建新事件
    ///
    /// # Arguments
    /// * `e` - 事件名称
    /// * `s` - 服务器标识
    ///
    /// # Returns
    /// 返回一个新的 Event 实例，时间戳自动设置为当前时间
    pub fn new(e: &str, s: &str) -> Self {
        Self {
            event: e.to_string(),
            server_id: s.to_string(),
            timestamp: Utc::now().timestamp(),
            stream_id: None,
            data: EventData::default(),
            signature: String::new(),
        }
    }

    /// 设置关联的流 ID
    ///
    /// # Arguments
    /// * `id` - 流 ID
    ///
    /// # Returns
    /// 返回修改后的事件实例（链式调用）
    pub fn with_stream(mut self, id: &str) -> Self {
        self.stream_id = Some(id.to_string());
        self
    }

    /// 设置事件数据
    ///
    /// # Arguments
    /// * `d` - 事件数据
    ///
    /// # Returns
    /// 返回修改后的事件实例（链式调用）
    pub fn with_data(mut self, d: EventData) -> Self {
        self.data = d;
        self
    }

    /// 设置签名
    ///
    /// # Arguments
    /// * `s` - HMAC-SHA256 签名
    ///
    /// # Returns
    /// 返回修改后的事件实例（链式调用）
    pub fn with_signature(mut self, s: String) -> Self {
        self.signature = s;
        self
    }
}
