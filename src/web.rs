use std::net::SocketAddr;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::db::{Database, DbError};
use crate::model::{CreateTaskInput, UpdateTaskInput, parse_task_id};

const INDEX_HTML: &str = include_str!("ui.html");

#[derive(Deserialize)]
struct ListQuery {
    completed: Option<bool>,
}

pub async fn serve(db: Database, port: u16) -> Result<(), Box<dyn std::error::Error>> {
    let app = Router::new()
        .route("/", get(index))
        .route("/api/tasks", get(list_tasks).post(create_task))
        .route(
            "/api/tasks/{id}",
            get(get_task).put(update_task).patch(update_task).delete(delete_task),
        )
        .with_state(db);

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    eprintln!("storysmith UI listening at http://{addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn list_tasks(
    State(db): State<Database>,
    Query(query): Query<ListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let tasks = db.list_tasks(query.completed)?;
    Ok(Json(json!(tasks)))
}

async fn create_task(
    State(db): State<Database>,
    Json(input): Json<CreateTaskInput>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let task = db.create_task(input)?;
    Ok((StatusCode::CREATED, Json(json!(task))))
}

async fn get_task(
    State(db): State<Database>,
    Path(raw_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let id = parse_task_id(&raw_id).map_err(DbError::from)?;
    let task = db.get_task(id)?;
    Ok(Json(json!(task)))
}

async fn update_task(
    State(db): State<Database>,
    Path(raw_id): Path<String>,
    Json(input): Json<UpdateTaskInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let id = parse_task_id(&raw_id).map_err(DbError::from)?;
    let task = db.update_task(id, input)?;
    Ok(Json(json!(task)))
}

async fn delete_task(
    State(db): State<Database>,
    Path(raw_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = parse_task_id(&raw_id).map_err(DbError::from)?;
    db.delete_task(id)?;
    Ok(StatusCode::NO_CONTENT)
}

struct ApiError(DbError);

impl From<DbError> for ApiError {
    fn from(err: DbError) -> Self {
        Self(err)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match &self.0 {
            DbError::NotFound(_) => StatusCode::NOT_FOUND,
            DbError::Model(_) => StatusCode::BAD_REQUEST,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, Json(json!({ "error": self.0.to_string() }))).into_response()
    }
}
