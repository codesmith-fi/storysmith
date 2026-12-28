use std::net::SocketAddr;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::db::{Database, DbError};
use crate::model::{
    CreateCommentInput, CreateProjectInput, CreateTaskInput, ProjectRef, ReopenTaskInput,
    UpdateTaskInput, MAX_ATTACHMENT_BYTES, parse_task_id,
};

const INDEX_HTML: &str = include_str!("ui.html");
/// A cropped, downscaled copy of `assets/storysmith_logo-1920.png`.
const LOGO_PNG: &[u8] = include_bytes!("logo.png");

#[derive(Deserialize)]
struct ListTasksQuery {
    completed: Option<bool>,
    project: Option<String>,
    q: Option<String>,
}

#[derive(Deserialize)]
struct ReorderTasksInput {
    ids: Vec<i64>,
}

#[derive(Deserialize)]
struct UploadAttachmentQuery {
    filename: Option<String>,
}

fn build_router(db: Database, port: u16) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/logo.png", get(logo))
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
            post(upload_attachment).layer(DefaultBodyLimit::max(MAX_ATTACHMENT_BYTES)),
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
            post(upload_comment_attachment).layer(DefaultBodyLimit::max(MAX_ATTACHMENT_BYTES)),
        )
        .layer(middleware::from_fn_with_state(port, require_local_origin))
        .with_state(db)
}

pub async fn serve(db: Database, port: u16) -> Result<(), Box<dyn std::error::Error>> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let bound_port = listener.local_addr()?.port();
    let app = build_router(db, bound_port);
    eprintln!("storysmith UI listening at http://127.0.0.1:{bound_port}");
    axum::serve(listener, app).await?;
    Ok(())
}

fn is_allowed_host(host: &str, port: u16) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    let with_port = [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ];
    if with_port.iter().any(|allowed| lower == *allowed) {
        return true;
    }
    port == 80 && matches!(lower.as_str(), "127.0.0.1" | "localhost" | "[::1]")
}

fn is_allowed_origin(origin: &str, port: u16) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    let with_port = [
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        format!("http://[::1]:{port}"),
    ];
    if with_port.iter().any(|allowed| lower == *allowed) {
        return true;
    }
    port == 80
        && matches!(
            lower.as_str(),
            "http://127.0.0.1" | "http://localhost" | "http://[::1]"
        )
}

fn validate_local_request(headers: &HeaderMap, path: &str, port: u16) -> Result<(), &'static str> {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .ok_or("Missing or invalid Host header")?;
    if !is_allowed_host(host, port) {
        return Err("Disallowed Host header");
    }

    if let Some(origin_val) = headers.get(header::ORIGIN) {
        let origin = origin_val.to_str().map_err(|_| "Invalid Origin header")?;
        if !is_allowed_origin(origin, port) {
            return Err("Disallowed Origin header");
        }
    }

    if path.starts_with("/api/")
        && let Some(fetch_site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok())
        && fetch_site.trim().eq_ignore_ascii_case("cross-site")
    {
        return Err("Cross-site API requests are not allowed");
    }

    Ok(())
}

async fn require_local_origin(State(port): State<u16>, req: Request, next: Next) -> Response {
    if let Err(msg) = validate_local_request(req.headers(), req.uri().path(), port) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": msg }))).into_response();
    }
    next.run(req).await
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn logo() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "image/png")], LOGO_PNG)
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
    let tasks = db.list_tasks(query.completed, project_ref.as_ref(), query.q.as_deref())?;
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
    db.mark_edited(task_id)?;
    Ok((StatusCode::CREATED, Json(json!(attachment))))
}

fn is_safe_inline_mime(mime: &str) -> bool {
    let normalized = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "image/png"
            | "image/jpeg"
            | "image/gif"
            | "image/webp"
            | "image/avif"
            | "image/bmp"
            | "text/plain"
            | "application/pdf"
    ) || normalized.starts_with("audio/")
        || normalized.starts_with("video/")
}

fn attachment_csp(mime: &str) -> &'static str {
    let normalized = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    if normalized == "application/pdf" {
        // `sandbox` can break built-in browser PDF viewers.
        "default-src 'none'"
    } else {
        "default-src 'none'; sandbox"
    }
}

async fn download_attachment(
    State(db): State<Database>,
    Path(attachment_id): Path<i64>,
) -> Result<Response, ApiError> {
    let (att, data) = db.get_attachment_data(attachment_id)?;
    let disposition_kind = if is_safe_inline_mime(&att.mime_type) {
        "inline"
    } else {
        "attachment"
    };
    let disposition = format!("{disposition_kind}; filename=\"{}\"", att.filename);
    let csp = attachment_csp(&att.mime_type);
    Ok((
        [
            (header::CONTENT_TYPE, att.mime_type),
            (header::CONTENT_DISPOSITION, disposition),
            (header::CONTENT_SECURITY_POLICY, csp.to_string()),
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
    if let Some(task_id) = db.delete_attachment(attachment_id)? {
        db.mark_edited(task_id)?;
    }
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

#[derive(Debug)]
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn list_tasks_query_filters_by_search_term() {
        let dir = tempdir().unwrap();
        let db = Database::open(dir.path().join("tasks.db")).unwrap();

        let t1 = db
            .create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "Build search bar".into(),
                description: String::new(),
                project: None,
                project_id: None,
            })
            .unwrap();
        let t2 = db
            .create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "Other task".into(),
                description: String::new(),
                project: None,
                project_id: None,
            })
            .unwrap();
        db.add_comment(
            t2.id,
            CreateCommentInput {
                author: String::new(),
                body: "Mentioned search in a comment".into(),
            },
        )
        .unwrap();
        db.create_task(CreateTaskInput {
            author: String::new(),
            task_type: None,
            severity: None,
            title: "Unrelated".into(),
            description: "Nothing here".into(),
            project: None,
            project_id: None,
        })
        .unwrap();

        let Json(val) = list_tasks(
            State(db),
            Query(ListTasksQuery {
                completed: None,
                project: None,
                q: Some("SEARCH".into()),
            }),
        )
        .await
        .unwrap();
        let ids: Vec<i64> = val
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, vec![t2.id, t1.id]);
    }

    #[tokio::test]
    async fn download_attachment_sets_safe_disposition_and_csp() {
        let dir = tempdir().unwrap();
        let db = Database::open(dir.path().join("tasks.db")).unwrap();
        let task = db
            .create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "XSS test".into(),
                description: String::new(),
                project: None,
                project_id: None,
            })
            .unwrap();

        let cases = [
            ("shot.png", Some("image/png"), "inline", "default-src 'none'; sandbox"),
            ("notes.txt", Some("text/plain"), "inline", "default-src 'none'; sandbox"),
            ("doc.pdf", Some("application/pdf"), "inline", "default-src 'none'"),
            ("clip.mp4", Some("video/mp4"), "inline", "default-src 'none'; sandbox"),
            ("audio.mp3", Some("audio/mpeg"), "inline", "default-src 'none'; sandbox"),
            ("page.html", Some("text/html"), "attachment", "default-src 'none'; sandbox"),
            ("upper.html", Some("TEXT/HTML; charset=utf-8"), "attachment", "default-src 'none'; sandbox"),
            ("icon.svg", Some("image/svg+xml"), "attachment", "default-src 'none'; sandbox"),
            ("doc.xhtml", Some("application/xhtml+xml"), "attachment", "default-src 'none'; sandbox"),
            ("data.xml", Some("application/xml"), "attachment", "default-src 'none'; sandbox"),
            ("script.js", Some("application/javascript"), "attachment", "default-src 'none'; sandbox"),
            ("blob.bin", None, "attachment", "default-src 'none'; sandbox"),
        ];

        for (filename, mime, expected_disp, expected_csp) in cases {
            let att = db
                .add_attachment(task.id, filename, mime, b"test-bytes")
                .unwrap();
            let resp = download_attachment(State(db.clone()), Path(att.id))
                .await
                .unwrap();
            let headers = resp.headers();

            let disp = headers
                .get(header::CONTENT_DISPOSITION)
                .unwrap()
                .to_str()
                .unwrap();
            assert_eq!(
                disp,
                format!("{expected_disp}; filename=\"{filename}\""),
                "wrong Content-Disposition for {filename}"
            );

            let csp = headers
                .get(header::CONTENT_SECURITY_POLICY)
                .unwrap()
                .to_str()
                .unwrap();
            assert_eq!(csp, expected_csp, "wrong CSP for {filename}");

            let nosniff = headers
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap()
                .to_str()
                .unwrap();
            assert_eq!(nosniff, "nosniff");
        }
    }

    #[test]
    fn validates_local_host_origin_and_fetch_site() {
        let make_headers = |pairs: &[(&str, &str)]| {
            let mut map = HeaderMap::new();
            for &(k, v) in pairs {
                map.insert(
                    header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                    header::HeaderValue::from_str(v).unwrap(),
                );
            }
            map
        };

        // Allowed local requests (browser same-origin & local curl without Origin).
        assert!(validate_local_request(&make_headers(&[("host", "127.0.0.1:3030")]), "/api/tasks", 3030).is_ok());
        assert!(validate_local_request(
            &make_headers(&[
                ("host", "localhost:3030"),
                ("origin", "http://localhost:3030"),
                ("sec-fetch-site", "same-origin"),
            ]),
            "/api/tasks",
            3030
        ).is_ok());
        assert!(validate_local_request(
            &make_headers(&[("host", "[::1]:3030"), ("origin", "http://[::1]:3030")]),
            "/api/tasks",
            3030
        ).is_ok());
        assert!(validate_local_request(
            &make_headers(&[("host", "localhost"), ("origin", "http://localhost")]),
            "/api/tasks",
            80
        ).is_ok());
        // Top-level navigation to UI from another page is allowed.
        assert!(validate_local_request(
            &make_headers(&[("host", "127.0.0.1:3030"), ("sec-fetch-site", "cross-site")]),
            "/",
            3030
        ).is_ok());

        // Missing or foreign Host (DNS rebinding).
        assert!(validate_local_request(&make_headers(&[]), "/api/tasks", 3030).is_err());
        assert!(validate_local_request(&make_headers(&[("host", "evil.example:3030")]), "/api/tasks", 3030).is_err());
        assert!(validate_local_request(&make_headers(&[("host", "127.0.0.1:9999")]), "/api/tasks", 3030).is_err());
        assert!(validate_local_request(&make_headers(&[("host", "localhost")]), "/api/tasks", 3030).is_err());

        // Foreign or null Origin (CSRF / sandboxed iframe).
        assert!(validate_local_request(
            &make_headers(&[("host", "127.0.0.1:3030"), ("origin", "http://evil.example")]),
            "/api/tasks",
            3030
        ).is_err());
        assert!(validate_local_request(
            &make_headers(&[("host", "127.0.0.1:3030"), ("origin", "http://127.0.0.1:3030.evil.example")]),
            "/api/tasks",
            3030
        ).is_err());
        assert!(validate_local_request(
            &make_headers(&[("host", "127.0.0.1:3030"), ("origin", "null")]),
            "/api/tasks",
            3030
        ).is_err());

        // Cross-site API request via Sec-Fetch-Site.
        assert!(validate_local_request(
            &make_headers(&[("host", "127.0.0.1:3030"), ("sec-fetch-site", "cross-site")]),
            "/api/tasks/1/attachments",
            3030
        ).is_err());
    }
}
