use axum::{routing::get, Router};

use serde::Serialize;
use sysinfo::System;
use utoipa::ToSchema;

use crate::api::response::ApiResponse;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SystemInfo {
    pub os: Option<String>,
    pub kernel: Option<String>,
    pub total_memory: u64,
    pub used_memory: u64,
    pub cpus: usize,
}

pub fn router() -> Router {
    Router::new().route("/system/info", get(handle_system_info))
}

#[utoipa::path(
    get,
    path = "/api/system/info",
    tag = "system",
    responses(
        (status = 200, description = "当前系统信息", body = ApiResponse<SystemInfo>)
    )
)]
pub async fn handle_system_info() -> ApiResponse<SystemInfo> {
    let mut sys = System::new_all();
    sys.refresh_all();

    ApiResponse::success(SystemInfo {
        os: System::name(),
        kernel: System::kernel_version(),
        total_memory: sys.total_memory(),
        used_memory: sys.used_memory(),
        cpus: sys.cpus().len(),
    })
}
