use axum::{
    extract::Query,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};

use crate::{
    api::response::{ApiResponse, PaginatedData},
    core::registry::{StreamInfo, StreamKind, StreamRegistry},
    media::transcode,
    protocols::rtmp::session_control::{kick_stream, kick_subscriber, KickReport},
};

// 分页查询参数
#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct PaginationParams {
    #[param(example = 1)]
    pub page: Option<u64>,
    #[param(example = 20)]
    pub page_size: Option<u64>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum KickTarget {
    Publisher,
    Subscribers,
    All,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct KickStreamRequest {
    #[schema(example = "live/test")]
    pub stream_id: Option<String>,
    #[schema(example = json!(["live/test", "record/demo"]))]
    pub stream_ids: Option<Vec<String>>,
    #[schema(example = "rtmp:127.0.0.1:53000:1")]
    pub subscriber_id: Option<String>,
    #[schema(example = json!(["rtmp:127.0.0.1:53000:1"]))]
    pub subscriber_ids: Option<Vec<String>>,
    pub target: Option<KickTarget>,
}

pub fn router() -> Router {
    Router::new()
        .route("/stream/list", get(handle_stream_list))
        .route("/stream/live/list", get(handle_live_stream_list))
        .route("/stream/vod/list", get(handle_vod_stream_list))
        .route("/stream/kick", post(handle_stream_kick))
}

#[utoipa::path(
    get,
    path = "/api/stream/list",
    tag = "stream",
    params(PaginationParams),
    responses(
        (status = 200, description = "全部流列表", body = ApiResponse<PaginatedData<StreamInfo>>)
    )
)]
pub async fn handle_stream_list(
    Query(params): Query<PaginationParams>,
) -> ApiResponse<PaginatedData<StreamInfo>> {
    paginated_streams(params, |_| true)
}

#[utoipa::path(
    get,
    path = "/api/stream/live/list",
    tag = "stream",
    params(PaginationParams),
    responses(
        (status = 200, description = "直播流列表", body = ApiResponse<PaginatedData<StreamInfo>>)
    )
)]
pub async fn handle_live_stream_list(
    Query(params): Query<PaginationParams>,
) -> ApiResponse<PaginatedData<StreamInfo>> {
    paginated_streams(params, |stream| stream.stream_kind != StreamKind::Vod)
}

#[utoipa::path(
    get,
    path = "/api/stream/vod/list",
    tag = "stream",
    params(PaginationParams),
    responses(
        (status = 200, description = "点播流列表", body = ApiResponse<PaginatedData<StreamInfo>>)
    )
)]
pub async fn handle_vod_stream_list(
    Query(params): Query<PaginationParams>,
) -> ApiResponse<PaginatedData<StreamInfo>> {
    paginated_streams(params, |stream| stream.stream_kind == StreamKind::Vod)
}

fn paginated_streams(
    params: PaginationParams,
    filter: impl Fn(&StreamInfo) -> bool,
) -> ApiResponse<PaginatedData<StreamInfo>> {
    let page = params.page.unwrap_or(1).max(1);
    let page_size = params.page_size.unwrap_or(20).clamp(1, 100);
    let offset = ((page - 1) * page_size) as usize;
    let list = StreamRegistry::global()
        .read()
        .list()
        .into_iter()
        .filter(filter)
        .collect::<Vec<_>>();
    let total = list.len() as u64;
    let page_list = list
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .map(with_transcode_snapshots)
        .collect();

    ApiResponse::success(PaginatedData::new(page_list, total, page, page_size))
}

fn with_transcode_snapshots(mut stream: StreamInfo) -> StreamInfo {
    let stream_id = if stream.app_id.is_empty() {
        stream.stream_id.clone()
    } else {
        format!("{}/{}", stream.app_id, stream.stream_id)
    };
    stream.transcodes = transcode::snapshots_for_stream(&stream_id);
    stream
}

#[utoipa::path(
    post,
    path = "/api/stream/kick",
    tag = "stream",
    request_body = KickStreamRequest,
    responses(
        (status = 200, description = "踢流命令结果", body = ApiResponse<KickReport>),
        (status = 400, description = "缺少 stream_id 或 subscriber_id", body = ApiResponse<KickReport>)
    )
)]
pub async fn handle_stream_kick(Json(request): Json<KickStreamRequest>) -> ApiResponse<KickReport> {
    let mut subscriber_ids = string_values(request.subscriber_id, request.subscriber_ids);
    let stream_ids = string_values(request.stream_id, request.stream_ids);

    if subscriber_ids.is_empty() && stream_ids.is_empty() {
        return ApiResponse::error(400, "stream_id or subscriber_id is required");
    };

    let target = request.target.unwrap_or(KickTarget::All);
    let (include_publisher, include_subscribers) = match target {
        KickTarget::Publisher => (true, false),
        KickTarget::Subscribers => (false, true),
        KickTarget::All => (true, true),
    };

    let mut matched = 0usize;
    let mut messages = Vec::new();

    for stream_id in stream_ids {
        let report = kick_stream(stream_id.clone(), include_publisher, include_subscribers).await;
        matched += report.matched;
        messages.push(format!("{}: {}", stream_id, report.message));
    }

    subscriber_ids.sort();
    subscriber_ids.dedup();
    for subscriber_id in subscriber_ids {
        let report = kick_subscriber(subscriber_id.clone()).await;
        matched += report.matched;
        messages.push(format!("{}: {}", subscriber_id, report.message));
    }

    ApiResponse::success(KickReport {
        matched,
        message: if messages.is_empty() {
            "no kick target".to_string()
        } else {
            messages.join("; ")
        },
    })
}

fn string_values(single: Option<String>, many: Option<Vec<String>>) -> Vec<String> {
    let mut values = Vec::new();
    if let Some(value) = single {
        values.push(value);
    }
    if let Some(many) = many {
        values.extend(many);
    }
    values = values
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect();
    values.sort();
    values.dedup();
    values
}
