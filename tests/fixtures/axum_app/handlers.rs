use axum::Router;
use axum::routing::{delete, get};

pub fn router() -> Router {
    Router::new()
        .route("/items", get(list_items).post(create_item))
        .route("/items/{id}", delete(delete_item))
        .nest("/users", users())
}

fn users() -> Router {
    Router::new()
        .route("/", get(list_users))
        .route("/{id}", get(read_user))
}

pub async fn home() -> &'static str {
    "home"
}

async fn list_items() -> &'static str {
    "items"
}

async fn create_item() -> &'static str {
    "created"
}

async fn delete_item() -> &'static str {
    "deleted"
}

async fn list_users() -> &'static str {
    "users"
}

async fn read_user() -> &'static str {
    "user"
}
