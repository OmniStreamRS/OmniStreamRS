use crate::api::{fs, routes};
use crate::utils::config::AppConfig;
use crate::utils::ip::get_ipv4_by_interface_name;
use axum::Router;
use std::net::SocketAddr;
use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;

#[derive(OpenApi)]
#[openapi(
    paths(
        routes::system::handle_system_info,
        routes::stream::handle_stream_list,
        routes::stream::handle_live_stream_list,
        routes::stream::handle_vod_stream_list,
        routes::stream::handle_stream_kick,
        routes::media::handle_record_list,
        routes::media::handle_record_start,
        routes::media::handle_media_job_list,
        routes::media::handle_media_job_cancel,
        routes::media::handle_screenshot_list,
        routes::media::handle_default_screenshot,
        routes::media::handle_screenshot_capture,
        routes::vod::handle_vod_asset_list,
        routes::vod::handle_vod_package_task_list,
        routes::vod::handle_vod_package_retry,
        routes::webhook::handle_webhook_config,
        routes::webhook::handle_webhook_test
    ),
    components(
        schemas(
            crate::api::response::ApiResponse<crate::api::routes::system::SystemInfo>,
            crate::api::response::ApiResponse<crate::api::response::PaginatedData<crate::core::registry::StreamInfo>>,
            crate::api::response::ApiResponse<crate::api::response::PaginatedData<crate::api::routes::media::MediaFileInfo>>,
            crate::api::response::ApiResponse<crate::api::routes::media::DefaultScreenshotInfo>,
            crate::api::response::ApiResponse<crate::api::routes::media::TriggerMediaResult>,
            crate::api::response::ApiResponse<crate::api::response::PaginatedData<crate::api::routes::media::MediaJobInfo>>,
            crate::api::response::ApiResponse<crate::api::routes::vod::VodAssetListData>,
            crate::api::response::ApiResponse<crate::api::routes::vod::VodPackageTaskListData>,
            crate::api::response::ApiResponse<crate::api::routes::vod::VodPackageTaskInfo>,
            crate::api::response::ApiResponse<crate::api::routes::webhook::WebhookConfigInfo>,
            crate::api::response::ApiResponse<crate::api::routes::webhook::WebhookTestResult>,
            crate::api::response::ApiResponse<crate::protocols::rtmp::session_control::KickReport>,
            crate::api::response::PaginatedData<crate::core::registry::StreamInfo>,
            crate::api::response::PaginatedData<crate::api::routes::media::MediaFileInfo>,
            crate::api::routes::system::SystemInfo,
            crate::api::routes::stream::PaginationParams,
            crate::api::routes::stream::KickStreamRequest,
            crate::api::routes::stream::KickTarget,
            crate::api::routes::media::MediaListParams,
            crate::api::routes::media::MediaFileInfo,
            crate::api::routes::media::DefaultScreenshotInfo,
            crate::api::routes::media::CaptureScreenshotRequest,
            crate::api::routes::media::StartRecordRequest,
            crate::api::routes::media::CancelMediaJobRequest,
            crate::api::routes::media::TriggerMediaResult,
            crate::api::routes::media::MediaJobInfo,
            crate::api::routes::media::MediaJobKind,
            crate::api::routes::media::MediaJobStatus,
            crate::api::routes::vod::VodApiProtocol,
            crate::api::routes::vod::VodAssetListParams,
            crate::api::routes::vod::VodPackageTaskParams,
            crate::api::routes::vod::VodPackageRetryRequest,
            crate::api::routes::vod::VodAssetListData,
            crate::api::routes::vod::VodPackageTaskListData,
            crate::api::routes::vod::VodAssetInfo,
            crate::api::routes::vod::VodPlaybackInfo,
            crate::api::routes::vod::VodStaticArtifactInfo,
            crate::api::routes::vod::VodPackageTaskInfo,
            crate::api::routes::webhook::WebhookEndpointInfo,
            crate::api::routes::webhook::WebhookConfigInfo,
            crate::api::routes::webhook::WebhookTestRequest,
            crate::api::routes::webhook::WebhookDeliveryResult,
            crate::api::routes::webhook::WebhookTestResult,
            crate::webhook::event::Event,
            crate::webhook::event::EventData,
            crate::core::registry::StreamInfo,
            crate::core::registry::StreamKind,
            crate::core::registry::SubscriberInfo,
            crate::core::registry::TranscodeRuntimeInfo,
            crate::core::registry::MediaInfo,
            crate::protocols::rtmp::session_control::KickReport
        )
    ),
    tags(
        (name = "system", description = "系统信息接口"),
        (name = "stream", description = "流列表与踢流接口"),
        (name = "media", description = "截图与录制视频文件接口"),
        (name = "vod", description = "VOD 资产索引与静态打包接口"),
        (name = "webhook", description = "Webhook 配置与测试接口")
    )
)]
pub(crate) struct ApiDoc;

pub async fn start_api_server(cfg: AppConfig) -> anyhow::Result<()> {
    if cfg.api.enabled {
        let addr: SocketAddr =
            format!("{}:{}", get_ipv4_by_interface_name("ens18"), "8081").parse()?;

        tracing::info!("Sever listening on http://{}", addr);

        let router = Router::new()
            .nest("/api", routes::system::router())
            .nest("/api", routes::stream::router())
            .nest(
                "/api",
                routes::webhook::router(routes::webhook::WebhookApiConfig {
                    config: cfg.webhook.clone(),
                }),
            )
            .nest(
                "/api",
                routes::media::router(routes::media::MediaApiConfig::from_config(
                    &cfg,
                    cfg.api.screenshot_path.clone(),
                    cfg.api.default_screenshot.clone(),
                )),
            )
            .nest(
                "/api",
                routes::vod::router(routes::vod::VodApiConfig::from_config(
                    &cfg.protocols.rtmp.vod,
                    &cfg.protocols.rtsp.vod,
                )),
            )
            .merge(SwaggerUi::new("/doc").url("/api-docs/openapi.json", ApiDoc::openapi()))
            .merge(fs::bind_fs_router());

        axum::serve(tokio::net::TcpListener::bind(addr).await?, router).await?;
    }

    Ok(())
}
