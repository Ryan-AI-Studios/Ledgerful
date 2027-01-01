use axum::Router;
use axum::routing::{post, put};

pub fn router() -> Router {
    Router::new()
        .route("/reload", post(reload))
        .route("/settings", put(save))
}

async fn reload() -> &'static str {
    "reloaded"
}

async fn save() -> &'static str {
    "saved"
}
