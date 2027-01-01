mod admin;

use self::admin::router as admin_router;
use axum::Router;
use axum::routing::get;

pub fn router() -> Router {
    Router::new()
        .route("/status", get(status))
        .nest("/admin", admin_router())
}

async fn status() -> &'static str {
    "status"
}
