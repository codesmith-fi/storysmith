use std::net::SocketAddr;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::db::{Database, DbError};
use crate::model::{
    CreateCommentInput, CreateProjectInput, CreateTaskInput, ProjectRef, ReopenTaskInput,
    UpdateTaskInput, parse_task_id,
};

const INDEX_HTML: &str = include_str!("ui.html");
const MAX_UPLOAD_BYTES: usize = 25 * 1024 * 1024;

#[derive(Deserialize)]
struct ListTasksQuery {
    completed: Option<bool>,
    project: Option<String>,
}

#[derive(Deserialize)]
struct ReorderTasksInput {
    ids: Vec<i64>,
}

#[derive(Deserialize)]
struct UploadAttachmentQuery {
    filename: Option<String>,
}

pub async fn serve(db: Database, port: u16) -> Result<(), Box<dyn std::error::Error>> {
    let app = Router::new()
        .route("/", get(index))
        .route("/api/revision", get(get_revision))
        .route("/api/projects", get(list_projects).post(create_project))
        .route("/api/projects/{id}", delete(delete_project))
        .route("/api/tasks", get(list_tasks).post(create_task))
        .route("/api/tasks/reorder", post(reorder_tasks))
        .route(
            "/api/tasks/{id}",
            get(get_task)
                .put(update_task)
                .patch(update_task)
                .delete(delete_task),
        )
        .route("/api/tasks/{id}/reopen", post(reopen_task))
        .route(
            "/api/tasks/{id}/attachments",
            post(upload_attachment).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route(
            "/api/attachments/{id}",
            get(download_attachment).delete(delete_attachment),
        )
        .route(
            "/api/tasks/{id}/comments",
            get(list_comments).post(create_comment),
        )
        .route("/api/comments/{id}", delete(delete_comment))
        .route(
            "/api/comments/{id}/attachments",
            post(upload_comment_attachment).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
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

async fn get_revision(State(db): State<Database>) -> Result<Json<serde_json::Value>, ApiError> {
    let revision = db.revision()?;
    Ok(Json(json!({ "revision": revision })))
}

async fn list_projects(State(db): State<Database>) -> Result<Json<serde_json::Value>, ApiError> {
    let projects = db.list_projects()?;
    Ok(Json(json!(projects)))
}

async fn create_project(
    State(db): State<Database>,
    Json(input): Json<CreateProjectInput>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let project = db.create_project(input)?;
    Ok((StatusCode::CREATED, Json(json!(project))))
}

async fn delete_project(
    State(db): State<Database>,
    Path(id_or_name): Path<String>,
) -> Result<StatusCode, ApiError> {
    db.delete_project(&id_or_name)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_tasks(
    State(db): State<Database>,
    Query(query): Query<ListTasksQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project_ref = query
        .project
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ProjectRef::from_query);
    let tasks = db.list_tasks(query.completed, project_ref.as_ref())?;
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

async fn reopen_task(
    State(db): State<Database>,
    Path(raw_id): Path<String>,
    Json(input): Json<ReopenTaskInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let id = parse_task_id(&raw_id).map_err(DbError::from)?;
    let task = db.reopen_task(id, input)?;
    Ok(Json(json!(task)))
}

async fn reorder_tasks(
    State(db): State<Database>,
    Json(input): Json<ReorderTasksInput>,
) -> Result<StatusCode, ApiError> {
    db.reorder_tasks(&input.ids)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_task(
    State(db): State<Database>,
    Path(raw_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = parse_task_id(&raw_id).map_err(DbError::from)?;
    db.delete_task(id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn upload_attachment(
    State(db): State<Database>,
    Path(raw_id): Path<String>,
    Query(query): Query<UploadAttachmentQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let task_id = parse_task_id(&raw_id).map_err(DbError::from)?;
    let filename = query.filename.as_deref().unwrap_or("attachment");
    let mime_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or(s).trim());

    let attachment = db.add_attachment(task_id, filename, mime_type, &body)?;
    Ok((StatusCode::CREATED, Json(json!(attachment))))
}

async fn download_attachment(
    State(db): State<Database>,
    Path(attachment_id): Path<i64>,
) -> Result<Response, ApiError> {
    let (att, data) = db.get_attachment_data(attachment_id)?;
    let disposition = format!("inline; filename=\"{}\"", att.filename);
    Ok((
        [
            (header::CONTENT_TYPE, att.mime_type),
            (header::CONTENT_DISPOSITION, disposition),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        data,
    )
        .into_response())
}

async fn delete_attachment(
    State(db): State<Database>,
    Path(attachment_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    db.delete_attachment(attachment_id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_comments(
    State(db): State<Database>,
    Path(raw_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let task_id = parse_task_id(&raw_id).map_err(DbError::from)?;
    let comments = db.list_comments(task_id)?;
    Ok(Json(json!(comments)))
}

async fn create_comment(
    State(db): State<Database>,
    Path(raw_id): Path<String>,
    Json(input): Json<CreateCommentInput>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let task_id = parse_task_id(&raw_id).map_err(DbError::from)?;
    let comment = db.add_comment(task_id, input)?;
    Ok((StatusCode::CREATED, Json(json!(comment))))
}

async fn delete_comment(
    State(db): State<Database>,
    Path(comment_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    db.delete_comment(comment_id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn upload_comment_attachment(
    State(db): State<Database>,
    Path(comment_id): Path<i64>,
    Query(query): Query<UploadAttachmentQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let filename = query.filename.as_deref().unwrap_or("attachment");
    let mime_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or(s).trim());

    let attachment = db.add_comment_attachment(comment_id, filename, mime_type, &body)?;
    Ok((StatusCode::CREATED, Json(json!(attachment))))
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
            DbError::NotFound(_)
            | DbError::AttachmentNotFound(_)
            | DbError::CommentNotFound(_)
            | DbError::ProjectNotFound(_) => StatusCode::NOT_FOUND,
            DbError::ProjectAlreadyExists(_)
            | DbError::ProjectHasTasks(_)
            | DbError::TaskNotCompleted(_)
            | DbError::ReopenRequiresComment(_) => StatusCode::CONFLICT,
            DbError::Model(_) => StatusCode::BAD_REQUEST,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, Json(json!({ "error": self.0.to_string() }))).into_response()
    }
}
