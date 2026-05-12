use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct ApiResponse<T: Serialize + ToSchema> {
    pub code: u16,
    pub message: String,
    pub data: Option<T>,
}

impl<T: Serialize + ToSchema> ApiResponse<T> {
    pub fn success(data: T) -> Self {
        Self {
            code: 200,
            message: "success".to_string(),
            data: Some(data),
        }
    }

    pub fn error(code: u16, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

// 实现 IntoResponse，让 ApiResponse 可以直接作为 handler 返回值
impl<T: Serialize + ToSchema> IntoResponse for ApiResponse<T> {
    fn into_response(self) -> Response {
        let status = if self.code == 200 {
            StatusCode::OK
        } else {
            // 可以按需要映射其他状态码
            StatusCode::from_u16(self.code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
        };
        (status, Json(self)).into_response()
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PaginatedData<T: Serialize + ToSchema> {
    pub list: Vec<T>,
    pub total: u64,
    pub page: u64,
    pub page_size: u64,
    pub total_pages: u64,
}

impl<T: Serialize + ToSchema> PaginatedData<T> {
    /// 创建分页数据，自动计算 total_pages
    pub fn new(list: Vec<T>, total: u64, page: u64, page_size: u64) -> Self {
        let total_pages = if page_size > 0 {
            total.div_ceil(page_size)
        } else {
            0
        };
        Self {
            list,
            total,
            page,
            page_size,
            total_pages,
        }
    }
}
