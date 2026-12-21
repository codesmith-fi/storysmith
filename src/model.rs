use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ModelError {
    #[error("title cannot be empty")]
    EmptyTitle,
    #[error("invalid task id '{0}': expected an integer or 'TASK-<n>'")]
    InvalidTaskId(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Task {
    pub id: i64,
    pub key: String,
    pub title: String,
    pub description: String,
    pub completed: bool,
    pub created_at: String,
}

impl Task {
    pub fn format_key(id: i64) -> String {
        format!("TASK-{id}")
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateTaskInput {
    pub title: String,
    #[serde(default)]
    pub description: String,
}

impl CreateTaskInput {
    pub fn validate(&self) -> Result<(String, String), ModelError> {
        let title = self.title.trim();
        if title.is_empty() {
            return Err(ModelError::EmptyTitle);
        }
        Ok((title.to_string(), self.description.trim().to_string()))
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct UpdateTaskInput {
    pub title: Option<String>,
    pub description: Option<String>,
    pub completed: Option<bool>,
}

impl UpdateTaskInput {
    pub fn validate(&self) -> Result<(Option<String>, Option<String>, Option<bool>), ModelError> {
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
        Ok((title, description, self.completed))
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
    fn validates_title() {
        let empty = CreateTaskInput {
            title: "   ".into(),
            description: String::new(),
        };
        assert!(matches!(empty.validate(), Err(ModelError::EmptyTitle)));

        let valid = CreateTaskInput {
            title: "  Buy milk  ".into(),
            description: "  2 liters ".into(),
        };
        assert_eq!(
            valid.validate().unwrap(),
            ("Buy milk".to_string(), "2 liters".to_string())
        );
    }
}
