use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ModelError {
    #[error("title cannot be empty")]
    EmptyTitle,
    #[error("project name cannot be empty")]
    EmptyProjectName,
    #[error("comment body cannot be empty")]
    EmptyCommentBody,
    #[error("a comment explaining why the task is reopened is required")]
    MissingReopenComment,
    #[error("invalid severity '{0}': expected LOW, MED, HIGH or SHOWSTOPPER")]
    InvalidSeverity(String),
    #[error("invalid task type '{0}': expected BUG or TASK")]
    InvalidTaskType(String),
    #[error("invalid task id '{0}': expected an integer or 'TASK-<n>'")]
    InvalidTaskId(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateProjectInput {
    pub name: String,
}

impl CreateProjectInput {
    pub fn validate(&self) -> Result<String, ModelError> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(ModelError::EmptyProjectName);
        }
        Ok(name.to_string())
    }
}

/// Identifies a project by either its numeric ID or its name.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ProjectRef {
    Id(i64),
    Name(String),
}

impl ProjectRef {
    pub fn from_query(raw: &str) -> Self {
        let trimmed = raw.trim();
        if let Ok(id) = trimmed.parse::<i64>()
            && id > 0
        {
            return Self::Id(id);
        }
        Self::Name(trimmed.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Attachment {
    pub id: i64,
    pub task_id: i64,
    #[serde(default)]
    pub comment_id: Option<i64>,
    pub filename: String,
    pub mime_type: String,
    pub size: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Comment {
    pub id: i64,
    pub task_id: i64,
    pub author: String,
    pub body: String,
    pub created_at: String,
    /// Written through the MCP interface.
    #[serde(default)]
    pub via_api: bool,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateCommentInput {
    #[serde(default)]
    pub author: String,
    pub body: String,
}

impl CreateCommentInput {
    pub fn validate(&self) -> Result<(String, String), ModelError> {
        let body = self.body.trim();
        if body.is_empty() {
            return Err(ModelError::EmptyCommentBody);
        }
        Ok((self.author.trim().to_string(), body.to_string()))
    }
}

/// Reopening a completed task always requires a comment stating the reason.
#[derive(Debug, Clone, Deserialize)]
pub struct ReopenTaskInput {
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub comment: String,
}

impl ReopenTaskInput {
    pub fn validate(&self) -> Result<(String, String), ModelError> {
        let comment = self.comment.trim();
        if comment.is_empty() {
            return Err(ModelError::MissingReopenComment);
        }
        Ok((self.author.trim().to_string(), comment.to_string()))
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(try_from = "String", rename_all = "UPPERCASE")]
pub enum Severity {
    Low,
    #[default]
    Med,
    High,
    Showstopper,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "LOW",
            Self::Med => "MED",
            Self::High => "HIGH",
            Self::Showstopper => "SHOWSTOPPER",
        }
    }
}

impl TryFrom<String> for Severity {
    type Error = ModelError;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "LOW" => Ok(Self::Low),
            "MED" | "MEDIUM" => Ok(Self::Med),
            "HIGH" => Ok(Self::High),
            "SHOWSTOPPER" => Ok(Self::Showstopper),
            _ => Err(ModelError::InvalidSeverity(raw)),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(try_from = "String", rename_all = "UPPERCASE")]
pub enum TaskType {
    Bug,
    #[default]
    Task,
}

impl TaskType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bug => "BUG",
            Self::Task => "TASK",
        }
    }
}

impl TryFrom<String> for TaskType {
    type Error = ModelError;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "BUG" => Ok(Self::Bug),
            "TASK" => Ok(Self::Task),
            _ => Err(ModelError::InvalidTaskType(raw)),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Task {
    pub id: i64,
    pub key: String,
    pub project_id: i64,
    pub project_name: String,
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub created_by: String,
    #[serde(default)]
    pub created_via_api: bool,
    /// Whether the latest edit came through the MCP interface.
    #[serde(default)]
    pub edited_via_api: bool,
    #[serde(rename = "type")]
    pub task_type: TaskType,
    pub severity: Severity,
    pub completed: bool,
    pub created_at: String,
    pub completed_at: Option<String>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub comments: Vec<Comment>,
}

impl Task {
    pub fn format_key(id: i64) -> String {
        format!("TASK-{id}")
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateTaskInput {
    /// Who creates the task. Optional, like a comment's author.
    #[serde(default, alias = "created_by")]
    pub author: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "type")]
    pub task_type: Option<TaskType>,
    #[serde(default)]
    pub severity: Option<Severity>,
    #[serde(default)]
    pub project: Option<ProjectRef>,
    #[serde(default)]
    pub project_id: Option<i64>,
}

impl CreateTaskInput {
    pub fn validate(&self) -> Result<(String, String, Option<ProjectRef>), ModelError> {
        let title = self.title.trim();
        if title.is_empty() {
            return Err(ModelError::EmptyTitle);
        }
        let project = self
            .project
            .clone()
            .or_else(|| self.project_id.map(ProjectRef::Id));
        Ok((title.to_string(), self.description.trim().to_string(), project))
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct UpdateTaskInput {
    pub title: Option<String>,
    pub description: Option<String>,
    #[serde(default, rename = "type")]
    pub task_type: Option<TaskType>,
    #[serde(default)]
    pub severity: Option<Severity>,
    pub completed: Option<bool>,
    #[serde(default)]
    pub project: Option<ProjectRef>,
    #[serde(default)]
    pub project_id: Option<i64>,
}

impl UpdateTaskInput {
    pub fn validate(
        &self,
    ) -> Result<(Option<String>, Option<String>, Option<bool>, Option<ProjectRef>), ModelError> {
        let title = match &self.title {
            Some(t) => {
                let trimmed = t.trim();
                if trimmed.is_empty() {
                    return Err(ModelError::EmptyTitle);
                }
                Some(trimmed.to_string())
            }
            None => None,
        };
        let description = self.description.as_ref().map(|d| d.trim().to_string());
        let project = self
            .project
            .clone()
            .or_else(|| self.project_id.map(ProjectRef::Id));
        Ok((title, description, self.completed, project))
    }
}

/// Largest attachment accepted by both the Web UI and the MCP server.
pub const MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;

/// Infers a MIME type from a filename extension.
pub fn guess_mime_type(filename: &str) -> &'static str {
    let ext = std::path::Path::new(filename)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());

    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("pdf") => "application/pdf",
        Some("txt") | Some("log") | Some("md") | Some("csv") => "text/plain; charset=utf-8",
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("zip") => "application/zip",
        Some("gz") | Some("tgz") => "application/gzip",
        Some("tar") => "application/x-tar",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        _ => "application/octet-stream",
    }
}

/// Parses either a plain integer ID (e.g. "42") or a human-readable key (e.g. "TASK-42", case-insensitive).
pub fn parse_task_id(raw: &str) -> Result<i64, ModelError> {
    let trimmed = raw.trim();
    let numeric = trimmed
        .strip_prefix("TASK-")
        .or_else(|| trimmed.strip_prefix("task-"))
        .unwrap_or(trimmed);

    numeric
        .parse::<i64>()
        .ok()
        .filter(|&id| id > 0)
        .ok_or_else(|| ModelError::InvalidTaskId(raw.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_numeric_and_prefixed_ids() {
        assert_eq!(parse_task_id("1").unwrap(), 1);
        assert_eq!(parse_task_id("TASK-42").unwrap(), 42);
        assert_eq!(parse_task_id("task-7").unwrap(), 7);
        assert!(parse_task_id("0").is_err());
        assert!(parse_task_id("TASK-abc").is_err());
        assert!(parse_task_id("").is_err());
    }

    #[test]
    fn validates_title_and_project_name() {
        let empty = CreateTaskInput {
            author: String::new(),
            task_type: None,
            severity: None,
            title: "   ".into(),
            description: String::new(),
            project: None,
            project_id: None,
        };
        assert!(matches!(empty.validate(), Err(ModelError::EmptyTitle)));

        let valid = CreateTaskInput {
            author: String::new(),
            task_type: None,
            severity: None,
            title: "  Buy milk  ".into(),
            description: "  2 liters ".into(),
            project: None,
            project_id: Some(2),
        };
        let (t, d, p) = valid.validate().unwrap();
        assert_eq!(t, "Buy milk");
        assert_eq!(d, "2 liters");
        assert!(matches!(p, Some(ProjectRef::Id(2))));

        let empty_proj = CreateProjectInput { name: "  ".into() };
        assert!(matches!(
            empty_proj.validate(),
            Err(ModelError::EmptyProjectName)
        ));
    }
}
