//! A small Axum application (0896). `cli_axum_mounts` compiles it, and also
//! indexes its text as a project.

mod api;
mod handlers;
mod health;

use self::health::router as health_router;
use axum::Router;
use axum::routing::get;

pub fn app() -> Router {
    Router::new()
        .route("/", get(handlers::home))
        .merge(health_router())
        .nest("/api", handlers::router())
        .nest("/v2", api::router())
}

fn main() {
    let _app = app();
}
