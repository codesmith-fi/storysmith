use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, types::Value as SqlValue};
use thiserror::Error;

use crate::model::{
    Attachment, Comment, CreateCommentInput, CreateProjectInput, CreateTaskInput, ModelError,
    Project, ProjectRef, ReopenTaskInput, Task, UpdateTaskInput, guess_mime_type,
    parse_task_id,
};
#[cfg(test)]
use crate::model::{Severity, TaskType};

pub const DEFAULT_PROJECT_NAME: &str = "General";

#[derive(Debug, Error)]
pub enum DbError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Model(#[from] ModelError),
    #[error("task not found: TASK-{0}")]
    NotFound(i64),
    #[error("task is not completed: TASK-{0}")]
    TaskNotCompleted(i64),
    #[error("TASK-{0} is completed: reopen it with the reopen action and a comment stating the reason")]
    ReopenRequiresComment(i64),
    #[error("attachment not found: {0}")]
    AttachmentNotFound(i64),
    #[error("comment not found: {0}")]
    CommentNotFound(i64),
    #[error("project not found: {0}")]
    ProjectNotFound(String),
    #[error("project already exists: {0}")]
    ProjectAlreadyExists(String),
    #[error("cannot delete project '{0}': it still has tasks")]
    ProjectHasTasks(String),
    #[error("database mutex poisoned")]
    Poisoned,
}

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
    /// Set for the MCP server's handle, so that its writes are marked.
    via_api: bool,
}

impl Database {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, DbError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;",
        )?;

        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
            via_api: false,
        };
        db.migrate()?;
        Ok(db)
    }

    /// The same database, marking everything written through it as coming from the API.
    pub fn via_api(mut self) -> Self {
        self.via_api = true;
        self
    }

    /// Records where the latest edit of a task came from.
    pub fn mark_edited(&self, task_id: i64) -> Result<(), DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        conn.execute(
            "UPDATE tasks SET edited_via_api = ?1 WHERE id = ?2",
            params![self.via_api, task_id],
        )?;
        Ok(())
    }

    fn migrate(&self) -> Result<(), DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let current_version: i64 =
            conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;

        if current_version < 1 {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS tasks (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    title TEXT NOT NULL,
                    description TEXT NOT NULL DEFAULT '',
                    completed INTEGER NOT NULL DEFAULT 0 CHECK (completed IN (0, 1)),
                    created_at TEXT NOT NULL
                );
                PRAGMA user_version = 1;",
            )?;
            tx.commit()?;
        }

        if current_version < 2 {
            let now = now_iso();
            let tx = conn.transaction()?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS projects (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
                    created_at TEXT NOT NULL
                );",
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO projects (name, created_at) VALUES (?1, ?2)",
                params![DEFAULT_PROJECT_NAME, now],
            )?;
            let default_project_id: i64 = tx.query_row(
                "SELECT id FROM projects WHERE name = ?1 COLLATE NOCASE",
                params![DEFAULT_PROJECT_NAME],
                |row| row.get(0),
            )?;

            let has_project_id: bool = tx
                .prepare("PRAGMA table_info(tasks);")?
                .query_map([], |row| row.get::<_, String>(1))?
                .filter_map(Result::ok)
                .any(|col| col == "project_id");

            if !has_project_id {
                tx.execute_batch(
                    "ALTER TABLE tasks ADD COLUMN project_id INTEGER REFERENCES projects(id) ON DELETE RESTRICT;",
                )?;
                tx.execute(
                    "UPDATE tasks SET project_id = ?1 WHERE project_id IS NULL",
                    params![default_project_id],
                )?;
            }

            tx.execute_batch("PRAGMA user_version = 2;")?;
            tx.commit()?;
        }

        if current_version < 3 {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS meta (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    revision INTEGER NOT NULL DEFAULT 0
                );
                INSERT OR IGNORE INTO meta (id, revision) VALUES (1, 0);

                CREATE TRIGGER IF NOT EXISTS trg_tasks_insert_rev
                AFTER INSERT ON tasks
                BEGIN
                    UPDATE meta SET revision = revision + 1 WHERE id = 1;
                END;

                CREATE TRIGGER IF NOT EXISTS trg_tasks_update_rev
                AFTER UPDATE ON tasks
                BEGIN
                    UPDATE meta SET revision = revision + 1 WHERE id = 1;
                END;

                CREATE TRIGGER IF NOT EXISTS trg_tasks_delete_rev
                AFTER DELETE ON tasks
                BEGIN
                    UPDATE meta SET revision = revision + 1 WHERE id = 1;
                END;

                CREATE TRIGGER IF NOT EXISTS trg_projects_insert_rev
                AFTER INSERT ON projects
                BEGIN
                    UPDATE meta SET revision = revision + 1 WHERE id = 1;
                END;

                CREATE TRIGGER IF NOT EXISTS trg_projects_update_rev
                AFTER UPDATE ON projects
                BEGIN
                    UPDATE meta SET revision = revision + 1 WHERE id = 1;
                END;

                CREATE TRIGGER IF NOT EXISTS trg_projects_delete_rev
                AFTER DELETE ON projects
                BEGIN
                    UPDATE meta SET revision = revision + 1 WHERE id = 1;
                END;

                PRAGMA user_version = 3;",
            )?;
            tx.commit()?;
        }

        if current_version < 4 {
            let now = now_iso();
            let tx = conn.transaction()?;
            let has_completed_at: bool = tx
                .prepare("PRAGMA table_info(tasks);")?
                .query_map([], |row| row.get::<_, String>(1))?
                .filter_map(Result::ok)
                .any(|col| col == "completed_at");

            if !has_completed_at {
                tx.execute_batch("ALTER TABLE tasks ADD COLUMN completed_at TEXT;")?;
            }

            tx.execute(
                "UPDATE tasks SET completed_at = ?1 WHERE completed = 1 AND completed_at IS NULL",
                params![now],
            )?;
            tx.execute_batch("PRAGMA user_version = 4;")?;
            tx.commit()?;
        }

        if current_version < 5 {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS attachments (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                    filename TEXT NOT NULL,
                    mime_type TEXT NOT NULL,
                    size INTEGER NOT NULL,
                    data BLOB NOT NULL,
                    created_at TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_attachments_task_id ON attachments(task_id);

                CREATE TRIGGER IF NOT EXISTS trg_attachments_insert_rev
                AFTER INSERT ON attachments
                BEGIN
                    UPDATE meta SET revision = revision + 1 WHERE id = 1;
                END;

                CREATE TRIGGER IF NOT EXISTS trg_attachments_delete_rev
                AFTER DELETE ON attachments
                BEGIN
                    UPDATE meta SET revision = revision + 1 WHERE id = 1;
                END;

                PRAGMA user_version = 5;",
            )?;
            tx.commit()?;
        }

        if current_version < 6 {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS comments (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                    author TEXT NOT NULL DEFAULT '',
                    body TEXT NOT NULL,
                    created_at TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_comments_task_id ON comments(task_id);

                CREATE TRIGGER IF NOT EXISTS trg_comments_insert_rev
                AFTER INSERT ON comments
                BEGIN
                    UPDATE meta SET revision = revision + 1 WHERE id = 1;
                END;

                CREATE TRIGGER IF NOT EXISTS trg_comments_delete_rev
                AFTER DELETE ON comments
                BEGIN
                    UPDATE meta SET revision = revision + 1 WHERE id = 1;
                END;

                PRAGMA user_version = 6;",
            )?;
            tx.commit()?;
        }

        if current_version < 7 {
            let tx = conn.transaction()?;
            let has_comment_id: bool = tx
                .prepare("PRAGMA table_info(attachments);")?
                .query_map([], |row| row.get::<_, String>(1))?
                .filter_map(Result::ok)
                .any(|col| col == "comment_id");

            if !has_comment_id {
                tx.execute_batch(
                    "ALTER TABLE attachments ADD COLUMN comment_id INTEGER REFERENCES comments(id) ON DELETE CASCADE;",
                )?;
            }

            tx.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_attachments_comment_id ON attachments(comment_id);
                 PRAGMA user_version = 7;",
            )?;
            tx.commit()?;
        }

        if current_version < 8 {
            let tx = conn.transaction()?;
            let has_position: bool = tx
                .prepare("PRAGMA table_info(tasks);")?
                .query_map([], |row| row.get::<_, String>(1))?
                .filter_map(Result::ok)
                .any(|col| col == "position");

            // NULL means "not prioritized yet"; such tasks sort first, newest on top.
            if !has_position {
                tx.execute_batch("ALTER TABLE tasks ADD COLUMN position INTEGER;")?;
            }

            tx.execute_batch("PRAGMA user_version = 8;")?;
            tx.commit()?;
        }

        if current_version < 9 {
            let tx = conn.transaction()?;
            let columns: HashSet<String> = tx
                .prepare("PRAGMA table_info(tasks);")?
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<Result<_, _>>()?;

            // The defaults fill in existing tasks, and keep inserts from older binaries working.
            if !columns.contains("type") {
                tx.execute_batch(
                    "ALTER TABLE tasks ADD COLUMN type TEXT NOT NULL DEFAULT 'TASK'
                     CHECK (type IN ('BUG', 'TASK'));",
                )?;
            }
            if !columns.contains("severity") {
                tx.execute_batch(
                    "ALTER TABLE tasks ADD COLUMN severity TEXT NOT NULL DEFAULT 'MED'
                     CHECK (severity IN ('LOW', 'MED', 'HIGH', 'SHOWSTOPPER'));",
                )?;
            }

            tx.execute_batch("PRAGMA user_version = 9;")?;
            tx.commit()?;
        }

        if current_version < 10 {
            let tx = conn.transaction()?;
            let has_created_by: bool = tx
                .prepare("PRAGMA table_info(tasks);")?
                .query_map([], |row| row.get::<_, String>(1))?
                .filter_map(Result::ok)
                .any(|col| col == "created_by");

            // Who created the existing tasks is unknown, so they stay empty.
            if !has_created_by {
                tx.execute_batch(
                    "ALTER TABLE tasks ADD COLUMN created_by TEXT NOT NULL DEFAULT '';",
                )?;
            }

            tx.execute_batch("PRAGMA user_version = 10;")?;
            tx.commit()?;
        }

        if current_version < 11 {
            let tx = conn.transaction()?;
            // Where existing rows came from is unknown, so none of them is marked.
            for (table, column) in [
                ("tasks", "created_via_api"),
                ("tasks", "edited_via_api"),
                ("comments", "via_api"),
            ] {
                let exists = tx
                    .prepare(&format!("PRAGMA table_info({table});"))?
                    .query_map([], |row| row.get::<_, String>(1))?
                    .filter_map(Result::ok)
                    .any(|col| col == column);
                if !exists {
                    tx.execute_batch(&format!(
                        "ALTER TABLE {table} ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0;"
                    ))?;
                }
            }

            tx.execute_batch("PRAGMA user_version = 11;")?;
            tx.commit()?;
        }

        Ok(())
    }

    pub fn revision(&self) -> Result<i64, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let rev: i64 = conn.query_row("SELECT revision FROM meta WHERE id = 1;", [], |row| {
            row.get(0)
        })?;
        Ok(rev)
    }

    #[cfg(test)]
    pub fn journal_mode(&self) -> Result<String, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode)
    }

    #[cfg(test)]
    pub fn schema_version(&self) -> Result<i64, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let version: i64 = conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
        Ok(version)
    }

    pub fn create_project(&self, input: CreateProjectInput) -> Result<Project, DbError> {
        let name = input.validate()?;
        let created_at = now_iso();
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;

        let exists: Option<i64> = conn
            .query_row(
                "SELECT id FROM projects WHERE name = ?1 COLLATE NOCASE",
                params![name],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Err(DbError::ProjectAlreadyExists(name));
        }

        conn.execute(
            "INSERT INTO projects (name, created_at) VALUES (?1, ?2)",
            params![name, created_at],
        )?;
        let id = conn.last_insert_rowid();

        Ok(Project {
            id,
            name,
            created_at,
        })
    }

    pub fn list_projects(&self) -> Result<Vec<Project>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, name, created_at
             FROM projects
             ORDER BY name COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([], row_to_project)?;
        let mut projects = Vec::new();
        for row in rows {
            projects.push(row?);
        }
        Ok(projects)
    }

    #[allow(dead_code)]
    pub fn get_or_create_project_by_name(&self, raw_name: &str) -> Result<Project, DbError> {
        let name = raw_name.trim();
        if name.is_empty() {
            return Err(DbError::Model(ModelError::EmptyProjectName));
        }
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        get_or_create_project_conn(&conn, name)
    }

    pub fn delete_project(&self, id_or_name: &str) -> Result<(), DbError> {
        let trimmed = id_or_name.trim();
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;

        let project = if let Ok(id) = trimmed.parse::<i64>() {
            conn.query_row(
                "SELECT id, name, created_at FROM projects WHERE id = ?1",
                params![id],
                row_to_project,
            )
            .optional()?
        } else {
            conn.query_row(
                "SELECT id, name, created_at FROM projects WHERE name = ?1 COLLATE NOCASE",
                params![trimmed],
                row_to_project,
            )
            .optional()?
        }
        .ok_or_else(|| DbError::ProjectNotFound(trimmed.to_string()))?;

        let task_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM tasks WHERE project_id = ?1",
            params![project.id],
            |row| row.get(0),
        )?;
        if task_count > 0 {
            return Err(DbError::ProjectHasTasks(project.name));
        }

        conn.execute("DELETE FROM projects WHERE id = ?1", params![project.id])?;
        Ok(())
    }

    pub fn create_task(&self, input: CreateTaskInput) -> Result<Task, DbError> {
        let (title, description, project_ref) = input.validate()?;
        let task_type = input.task_type.unwrap_or_default();
        let severity = input.severity.unwrap_or_default();
        let created_by = input.author.trim().to_string();
        let created_at = now_iso();
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;

        let project = match project_ref {
            Some(pref) => resolve_project_conn(&conn, &pref, true)?,
            None => get_or_create_project_conn(&conn, DEFAULT_PROJECT_NAME)?,
        };

        conn.execute(
            "INSERT INTO tasks (project_id, title, description, completed, created_at, completed_at, type, severity, created_by, created_via_api)
             VALUES (?1, ?2, ?3, 0, ?4, NULL, ?5, ?6, ?7, ?8)",
            params![
                project.id,
                title,
                description,
                created_at,
                task_type.as_str(),
                severity.as_str(),
                created_by,
                self.via_api
            ],
        )?;
        let id = conn.last_insert_rowid();

        Ok(Task {
            id,
            key: Task::format_key(id),
            project_id: project.id,
            project_name: project.name,
            title,
            description,
            created_by,
            created_via_api: self.via_api,
            edited_via_api: false,
            task_type,
            severity,
            completed: false,
            created_at,
            completed_at: None,
            attachments: Vec::new(),
            comments: Vec::new(),
        })
    }

    pub fn list_tasks(
        &self,
        completed: Option<bool>,
        project: Option<&ProjectRef>,
        search: Option<&str>,
    ) -> Result<Vec<Task>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;

        let project_filter_id = match project {
            Some(pref) => Some(resolve_project_conn(&conn, pref, false)?.id),
            None => None,
        };

        let needle = search
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let wanted_id = needle.as_deref().and_then(|q| parse_task_id(q).ok());

        let mut conditions = Vec::new();
        let mut params_vec: Vec<SqlValue> = Vec::new();

        if let Some(flag) = completed {
            conditions.push(format!("t.completed = ?{}", params_vec.len() + 1));
            params_vec.push(SqlValue::Integer(flag as i64));
        }
        if let Some(pid) = project_filter_id {
            conditions.push(format!("t.project_id = ?{}", params_vec.len() + 1));
            params_vec.push(SqlValue::Integer(pid));
        }

        let where_clause = if conditions.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", conditions.join(" AND "))
        };

        let sql = format!(
            "SELECT t.id, t.project_id, p.name, t.title, t.description, t.completed, t.created_at, t.completed_at, t.type, t.severity, t.created_by, t.created_via_api, t.edited_via_api
             FROM tasks t
             JOIN projects p ON p.id = t.project_id
             {where_clause}
             ORDER BY
               t.completed ASC,
               CASE WHEN t.completed = 0 THEN t.position END ASC,
               CASE WHEN t.completed = 0 THEN t.created_at END DESC,
               CASE WHEN t.completed = 1 THEN COALESCE(t.completed_at, t.created_at) END DESC,
               t.id DESC"
        );

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params_vec), row_to_task)?;
        let mut tasks = Vec::new();
        for row in rows {
            let mut task = row?;
            let comments = list_comments_conn(&conn, task.id)?;
            if let Some(ref q) = needle {
                let matches = wanted_id == Some(task.id)
                    || task.title.to_lowercase().contains(q)
                    || task.description.to_lowercase().contains(q)
                    || task.created_by.to_lowercase().contains(q)
                    || comments.iter().any(|c| {
                        c.body.to_lowercase().contains(q) || c.author.to_lowercase().contains(q)
                    });
                if !matches {
                    continue;
                }
            }
            task.comments = comments;
            task.attachments = list_attachments_conn(&conn, task.id)?;
            tasks.push(task);
        }

        Ok(tasks)
    }

    pub fn get_task(&self, id: i64) -> Result<Task, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        get_task_conn(&conn, id)
    }

    pub fn update_task(&self, id: i64, input: UpdateTaskInput) -> Result<Task, DbError> {
        let (title, description, completed, project_ref) = input.validate()?;
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;

        let existing = get_task_conn(&conn, id)?;
        if existing.completed && completed == Some(false) {
            return Err(DbError::ReopenRequiresComment(id));
        }
        let new_title = title.unwrap_or(existing.title);
        let new_description = description.unwrap_or(existing.description);
        let new_completed = completed.unwrap_or(existing.completed);
        let new_type = input.task_type.unwrap_or(existing.task_type);
        let new_severity = input.severity.unwrap_or(existing.severity);
        let (new_project_id, new_project_name) = match project_ref {
            Some(pref) => {
                let p = resolve_project_conn(&conn, &pref, true)?;
                (p.id, p.name)
            }
            None => (existing.project_id, existing.project_name),
        };

        let new_completed_at = match (existing.completed, new_completed) {
            (false, true) => Some(now_iso()),
            _ => existing.completed_at,
        };

        conn.execute(
            "UPDATE tasks
             SET project_id = ?1, title = ?2, description = ?3, completed = ?4, completed_at = ?5,
                 type = ?6, severity = ?7, edited_via_api = ?8
             WHERE id = ?9",
            params![
                new_project_id,
                new_title,
                new_description,
                new_completed as i64,
                new_completed_at,
                new_type.as_str(),
                new_severity.as_str(),
                self.via_api,
                id
            ],
        )?;

        let attachments = list_attachments_conn(&conn, id)?;
        let comments = list_comments_conn(&conn, id)?;
        Ok(Task {
            id,
            key: Task::format_key(id),
            project_id: new_project_id,
            project_name: new_project_name,
            title: new_title,
            description: new_description,
            created_by: existing.created_by,
            created_via_api: existing.created_via_api,
            edited_via_api: self.via_api,
            task_type: new_type,
            severity: new_severity,
            completed: new_completed,
            created_at: existing.created_at,
            completed_at: new_completed_at,
            attachments,
            comments,
        })
    }

    /// Reopens a completed task and records the mandatory reason as a comment, atomically.
    pub fn reopen_task(&self, id: i64, input: ReopenTaskInput) -> Result<Task, DbError> {
        let (author, comment) = input.validate()?;
        let mut conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        if !get_task_conn(&tx, id)?.completed {
            return Err(DbError::TaskNotCompleted(id));
        }
        tx.execute(
            "UPDATE tasks SET completed = 0, completed_at = NULL, position = NULL, edited_via_api = ?2
             WHERE id = ?1",
            params![id, self.via_api],
        )?;
        tx.execute(
            "INSERT INTO comments (task_id, author, body, created_at, via_api)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, author, comment, now_iso(), self.via_api],
        )?;
        let task = get_task_conn(&tx, id)?;
        tx.commit()?;
        Ok(task)
    }

    /// Rearranges open tasks into the order of `ids`. The listed tasks only trade places
    /// among themselves, so reordering a filtered view leaves all other tasks where they are.
    /// Ids that are unknown or already completed are ignored.
    pub fn reorder_tasks(&self, ids: &[i64]) -> Result<(), DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let current: Vec<i64> = tx
            .prepare(
                "SELECT id FROM tasks WHERE completed = 0
                 ORDER BY position ASC, created_at DESC, id DESC",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;

        let open: HashSet<i64> = current.iter().copied().collect();
        let mut listed = HashSet::new();
        let wanted: Vec<i64> = ids
            .iter()
            .copied()
            .filter(|id| open.contains(id) && listed.insert(*id))
            .collect();

        let mut next = wanted.iter();
        for (position, id) in current.iter().enumerate() {
            let id = if listed.contains(id) {
                next.next().unwrap_or(id)
            } else {
                id
            };
            tx.execute(
                "UPDATE tasks SET position = ?1 WHERE id = ?2 AND position IS NOT ?1",
                params![position as i64, id],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    pub fn delete_task(&self, id: i64) -> Result<(), DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let affected = conn.execute("DELETE FROM tasks WHERE id = ?1", params![id])?;
        if affected == 0 {
            return Err(DbError::NotFound(id));
        }
        Ok(())
    }

    pub fn add_attachment(
        &self,
        task_id: i64,
        filename: &str,
        mime_type: Option<&str>,
        data: &[u8],
    ) -> Result<Attachment, DbError> {
        let clean_name = sanitize_filename(filename);
        let resolved_mime = mime_type
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "application/octet-stream")
            .unwrap_or_else(|| guess_mime_type(&clean_name))
            .to_string();
        let size = data.len() as i64;
        let created_at = now_iso();

        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let exists: Option<i64> = conn
            .query_row("SELECT id FROM tasks WHERE id = ?1", params![task_id], |r| {
                r.get(0)
            })
            .optional()?;
        if exists.is_none() {
            return Err(DbError::NotFound(task_id));
        }

        conn.execute(
            "INSERT INTO attachments (task_id, comment_id, filename, mime_type, size, data, created_at)
             VALUES (?1, NULL, ?2, ?3, ?4, ?5, ?6)",
            params![task_id, clean_name, resolved_mime, size, data, created_at],
        )?;
        let id = conn.last_insert_rowid();

        Ok(Attachment {
            id,
            task_id,
            comment_id: None,
            filename: clean_name,
            mime_type: resolved_mime,
            size,
            created_at,
        })
    }

    pub fn add_comment_attachment(
        &self,
        comment_id: i64,
        filename: &str,
        mime_type: Option<&str>,
        data: &[u8],
    ) -> Result<Attachment, DbError> {
        let clean_name = sanitize_filename(filename);
        let resolved_mime = mime_type
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "application/octet-stream")
            .unwrap_or_else(|| guess_mime_type(&clean_name))
            .to_string();
        let size = data.len() as i64;
        let created_at = now_iso();

        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let task_id: i64 = conn
            .query_row(
                "SELECT task_id FROM comments WHERE id = ?1",
                params![comment_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(DbError::CommentNotFound(comment_id))?;

        conn.execute(
            "INSERT INTO attachments (task_id, comment_id, filename, mime_type, size, data, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                task_id,
                comment_id,
                clean_name,
                resolved_mime,
                size,
                data,
                created_at
            ],
        )?;
        let id = conn.last_insert_rowid();

        Ok(Attachment {
            id,
            task_id,
            comment_id: Some(comment_id),
            filename: clean_name,
            mime_type: resolved_mime,
            size,
            created_at,
        })
    }

    pub fn get_attachment_data(&self, attachment_id: i64) -> Result<(Attachment, Vec<u8>), DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        conn.query_row(
            "SELECT id, task_id, comment_id, filename, mime_type, size, created_at, data
             FROM attachments
             WHERE id = ?1",
            params![attachment_id],
            |row| {
                let att = Attachment {
                    id: row.get(0)?,
                    task_id: row.get(1)?,
                    comment_id: row.get(2)?,
                    filename: row.get(3)?,
                    mime_type: row.get(4)?,
                    size: row.get(5)?,
                    created_at: row.get(6)?,
                };
                let data: Vec<u8> = row.get(7)?;
                Ok((att, data))
            },
        )
        .optional()?
        .ok_or(DbError::AttachmentNotFound(attachment_id))
    }

    /// Returns the task's id if the attachment belonged to the task itself, not to a comment.
    pub fn delete_attachment(&self, attachment_id: i64) -> Result<Option<i64>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        conn.query_row(
            "DELETE FROM attachments WHERE id = ?1
             RETURNING CASE WHEN comment_id IS NULL THEN task_id END",
            params![attachment_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(DbError::AttachmentNotFound(attachment_id))
    }

    pub fn add_comment(&self, task_id: i64, input: CreateCommentInput) -> Result<Comment, DbError> {
        let (author, body) = input.validate()?;
        let created_at = now_iso();
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;

        let exists: Option<i64> = conn
            .query_row("SELECT id FROM tasks WHERE id = ?1", params![task_id], |r| {
                r.get(0)
            })
            .optional()?;
        if exists.is_none() {
            return Err(DbError::NotFound(task_id));
        }

        conn.execute(
            "INSERT INTO comments (task_id, author, body, created_at, via_api)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![task_id, author, body, created_at, self.via_api],
        )?;
        let id = conn.last_insert_rowid();

        Ok(Comment {
            id,
            task_id,
            author,
            body,
            created_at,
            via_api: self.via_api,
            attachments: Vec::new(),
        })
    }

    pub fn list_comments(&self, task_id: i64) -> Result<Vec<Comment>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let exists: Option<i64> = conn
            .query_row("SELECT id FROM tasks WHERE id = ?1", params![task_id], |r| {
                r.get(0)
            })
            .optional()?;
        if exists.is_none() {
            return Err(DbError::NotFound(task_id));
        }
        list_comments_conn(&conn, task_id)
    }

    pub fn delete_comment(&self, comment_id: i64) -> Result<(), DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let affected = conn.execute("DELETE FROM comments WHERE id = ?1", params![comment_id])?;
        if affected == 0 {
            return Err(DbError::CommentNotFound(comment_id));
        }
        Ok(())
    }
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn get_or_create_project_conn(conn: &Connection, raw_name: &str) -> Result<Project, DbError> {
    let name = raw_name.trim();
    if name.is_empty() {
        return Err(DbError::Model(ModelError::EmptyProjectName));
    }

    if let Some(existing) = conn
        .query_row(
            "SELECT id, name, created_at FROM projects WHERE name = ?1 COLLATE NOCASE",
            params![name],
            row_to_project,
        )
        .optional()?
    {
        return Ok(existing);
    }

    let created_at = now_iso();
    conn.execute(
        "INSERT INTO projects (name, created_at) VALUES (?1, ?2)",
        params![name, created_at],
    )?;
    Ok(Project {
        id: conn.last_insert_rowid(),
        name: name.to_string(),
        created_at,
    })
}

fn resolve_project_conn(
    conn: &Connection,
    pref: &ProjectRef,
    create_if_missing: bool,
) -> Result<Project, DbError> {
    match pref {
        ProjectRef::Id(id) => conn
            .query_row(
                "SELECT id, name, created_at FROM projects WHERE id = ?1",
                params![id],
                row_to_project,
            )
            .optional()?
            .ok_or_else(|| DbError::ProjectNotFound(id.to_string())),
        ProjectRef::Name(raw_name) => {
            if create_if_missing {
                get_or_create_project_conn(conn, raw_name)
            } else {
                let name = raw_name.trim();
                conn.query_row(
                    "SELECT id, name, created_at FROM projects WHERE name = ?1 COLLATE NOCASE",
                    params![name],
                    row_to_project,
                )
                .optional()?
                .ok_or_else(|| DbError::ProjectNotFound(name.to_string()))
            }
        }
    }
}

fn sanitize_filename(raw: &str) -> String {
    let base = std::path::Path::new(raw.trim())
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\\' && *c != '/')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "attachment".to_string()
    } else {
        trimmed.to_string()
    }
}

fn list_attachments_conn(conn: &Connection, task_id: i64) -> Result<Vec<Attachment>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, task_id, comment_id, filename, mime_type, size, created_at
         FROM attachments
         WHERE task_id = ?1 AND comment_id IS NULL
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map(params![task_id], row_to_attachment)?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row?);
    }
    Ok(items)
}

fn list_comment_attachments_conn(
    conn: &Connection,
    comment_id: i64,
) -> Result<Vec<Attachment>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, task_id, comment_id, filename, mime_type, size, created_at
         FROM attachments
         WHERE comment_id = ?1
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map(params![comment_id], row_to_attachment)?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row?);
    }
    Ok(items)
}

fn row_to_attachment(row: &Row<'_>) -> rusqlite::Result<Attachment> {
    Ok(Attachment {
        id: row.get(0)?,
        task_id: row.get(1)?,
        comment_id: row.get(2)?,
        filename: row.get(3)?,
        mime_type: row.get(4)?,
        size: row.get(5)?,
        created_at: row.get(6)?,
    })
}

fn list_comments_conn(conn: &Connection, task_id: i64) -> Result<Vec<Comment>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, task_id, author, body, created_at, via_api
         FROM comments
         WHERE task_id = ?1
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map(params![task_id], |row| {
        Ok(Comment {
            id: row.get(0)?,
            task_id: row.get(1)?,
            author: row.get(2)?,
            body: row.get(3)?,
            created_at: row.get(4)?,
            via_api: row.get(5)?,
            attachments: Vec::new(),
        })
    })?;
    let mut items = Vec::new();
    for row in rows {
        let mut comment = row?;
        comment.attachments = list_comment_attachments_conn(conn, comment.id)?;
        items.push(comment);
    }
    Ok(items)
}

fn get_task_conn(conn: &Connection, id: i64) -> Result<Task, DbError> {
    let mut task = conn
        .query_row(
            "SELECT t.id, t.project_id, p.name, t.title, t.description, t.completed, t.created_at, t.completed_at, t.type, t.severity, t.created_by, t.created_via_api, t.edited_via_api
             FROM tasks t
             JOIN projects p ON p.id = t.project_id
             WHERE t.id = ?1",
            params![id],
            row_to_task,
        )
        .optional()?
        .ok_or(DbError::NotFound(id))?;
    task.attachments = list_attachments_conn(conn, id)?;
    task.comments = list_comments_conn(conn, id)?;
    Ok(task)
}

fn row_to_project(row: &Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        created_at: row.get(2)?,
    })
}

fn parse_column<T>(row: &Row<'_>, index: usize) -> rusqlite::Result<T>
where
    T: TryFrom<String, Error = ModelError>,
{
    T::try_from(row.get::<_, String>(index)?).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn row_to_task(row: &Row<'_>) -> rusqlite::Result<Task> {
    let id: i64 = row.get(0)?;
    let completed_int: i64 = row.get(5)?;
    Ok(Task {
        id,
        key: Task::format_key(id),
        project_id: row.get(1)?,
        project_name: row.get(2)?,
        title: row.get(3)?,
        description: row.get(4)?,
        completed: completed_int != 0,
        created_at: row.get(6)?,
        completed_at: row.get(7)?,
        task_type: parse_column(row, 8)?,
        severity: parse_column(row, 9)?,
        created_by: row.get(10)?,
        created_via_api: row.get(11)?,
        edited_via_api: row.get(12)?,
        attachments: Vec::new(),
        comments: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn test_db() -> (tempfile::TempDir, Database) {
        let dir = tempdir().unwrap();
        let db = Database::open(dir.path().join("tasks.db")).unwrap();
        (dir, db)
    }

    #[test]
    fn initializes_wal_mode() {
        let (_dir, db) = test_db();
        assert_eq!(db.journal_mode().unwrap().to_lowercase(), "wal");
    }

    #[test]
    fn runs_versioned_migrations_idempotently() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("tasks.db");

        let db = Database::open(&path).unwrap();
        assert_eq!(db.schema_version().unwrap(), 11);
        drop(db);

        let reopened = Database::open(&path).unwrap();
        assert_eq!(reopened.schema_version().unwrap(), 11);
        assert_eq!(reopened.list_projects().unwrap().len(), 1);
    }

    #[test]
    fn comment_crud_validation_and_cascade_delete() {
        let (_dir, db) = test_db();
        let task = db
            .create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "Handover thread".into(),
                description: "Initial context".into(),
                project: None,
                project_id: None,
            })
            .unwrap();

        assert!(matches!(
            db.add_comment(
                task.id,
                CreateCommentInput {
                    author: "Agent".into(),
                    body: "   ".into(),
                }
            ),
            Err(DbError::Model(ModelError::EmptyCommentBody))
        ));

        let rev_before = db.revision().unwrap();
        let c1 = db
            .add_comment(
                task.id,
                CreateCommentInput {
                    author: "Antigravity".into(),
                    body: "6C5 done, CTest 45/45".into(),
                },
            )
            .unwrap();
        assert!(db.revision().unwrap() > rev_before);

        let c2 = db
            .add_comment(
                task.id,
                CreateCommentInput {
                    author: "".into(),
                    body: "Picked up 6C6".into(),
                },
            )
            .unwrap();

        let att = db
            .add_comment_attachment(c2.id, "trace.log", None, b"stack trace here")
            .unwrap();
        assert_eq!(att.comment_id, Some(c2.id));
        assert_eq!(att.task_id, task.id);

        let fetched = db.get_task(task.id).unwrap();
        assert_eq!(fetched.comments.len(), 2);
        assert_eq!(fetched.attachments.len(), 0); // comment attachment stays separate from task attachments
        assert_eq!(fetched.comments[0].author, "Antigravity");
        assert_eq!(fetched.comments[1].body, "Picked up 6C6");
        assert_eq!(fetched.comments[1].attachments.len(), 1);

        db.delete_comment(c1.id).unwrap();
        assert_eq!(db.list_comments(task.id).unwrap().len(), 1);
        assert!(matches!(
            db.delete_comment(c1.id),
            Err(DbError::CommentNotFound(_))
        ));

        // Deleting task cascades comment and comment-attachment deletion
        db.delete_task(task.id).unwrap();
        assert!(matches!(
            db.delete_comment(c2.id),
            Err(DbError::CommentNotFound(_))
        ));
        assert!(matches!(
            db.get_attachment_data(att.id),
            Err(DbError::AttachmentNotFound(_))
        ));
    }

    #[test]
    fn attachment_crud_and_cascade_delete() {
        let (_dir, db) = test_db();
        let task = db
            .create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "Bug with screenshot".into(),
                description: String::new(),
                project: None,
                project_id: None,
            })
            .unwrap();

        let img_bytes = b"\x89PNG\r\n\x1a\nfake";

        let rev_before = db.revision().unwrap();
        let att1 = db
            .add_attachment(task.id, "shot.png", None, img_bytes)
            .unwrap();
        assert_eq!(att1.filename, "shot.png");
        assert_eq!(att1.mime_type, "image/png");
        assert_eq!(att1.size, img_bytes.len() as i64);
        assert!(db.revision().unwrap() > rev_before);

        let att2 = db
            .add_attachment(task.id, "crash.log", None, b"panic at line 10")
            .unwrap();
        assert_eq!(att2.mime_type, "text/plain; charset=utf-8");

        let fetched = db.get_task(task.id).unwrap();
        assert_eq!(fetched.attachments.len(), 2);

        let (meta, data) = db.get_attachment_data(att1.id).unwrap();
        assert_eq!(meta.filename, "shot.png");
        assert_eq!(data, img_bytes);

        db.delete_attachment(att2.id).unwrap();
        assert_eq!(db.get_task(task.id).unwrap().attachments.len(), 1);

        // Deleting task cascades attachment deletion
        db.delete_task(task.id).unwrap();
        assert!(matches!(
            db.get_attachment_data(att1.id),
            Err(DbError::AttachmentNotFound(_))
        ));
    }

    #[test]
    fn sets_preserves_and_clears_completed_at() {
        let (_dir, db) = test_db();
        let task = db
            .create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "Track completion".into(),
                description: String::new(),
                project: None,
                project_id: None,
            })
            .unwrap();
        assert!(task.completed_at.is_none());

        let done = db
            .update_task(
                task.id,
                UpdateTaskInput {
                    completed: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(done.completed);
        let done_ts = done.completed_at.clone().expect("completed_at should be set");

        // Editing title while staying completed preserves completed_at
        let edited = db
            .update_task(
                task.id,
                UpdateTaskInput {
                    title: Some("Still done".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(edited.completed_at.as_deref(), Some(done_ts.as_str()));

        // Reopening clears completed_at
        let reopened = db
            .reopen_task(
                task.id,
                ReopenTaskInput {
                    author: String::new(),
                    comment: "Not done yet".into(),
                },
            )
            .unwrap();
        assert!(!reopened.completed);
        assert!(reopened.completed_at.is_none());
    }

    #[test]
    fn reopening_requires_a_comment() {
        let (_dir, db) = test_db();
        let reopen = |id: i64, comment: &str| {
            db.reopen_task(
                id,
                ReopenTaskInput {
                    author: " Erno ".into(),
                    comment: comment.into(),
                },
            )
        };
        let set_completed = |id: i64, completed: bool| {
            db.update_task(
                id,
                UpdateTaskInput {
                    title: Some("Changed".into()),
                    completed: Some(completed),
                    ..Default::default()
                },
            )
        };
        let id = db
            .create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "Reopen me".into(),
                description: String::new(),
                project: None,
                project_id: None,
            })
            .unwrap()
            .id;

        // An open task cannot be reopened, and no comment is left behind
        assert!(matches!(
            reopen(id, "why"),
            Err(DbError::TaskNotCompleted(_))
        ));
        assert!(matches!(reopen(999, "why"), Err(DbError::NotFound(999))));
        assert!(db.list_comments(id).unwrap().is_empty());

        // completed: false on an already open task stays a harmless no-op
        assert!(!set_completed(id, false).unwrap().completed);
        let done = set_completed(id, true).unwrap();

        // Neither an empty comment nor a plain update reopens the task
        assert!(matches!(
            reopen(id, "  \n "),
            Err(DbError::Model(ModelError::MissingReopenComment))
        ));
        assert!(matches!(
            set_completed(id, false),
            Err(DbError::ReopenRequiresComment(_))
        ));
        assert_eq!(db.get_task(id).unwrap(), done);

        let reopened = reopen(id, " Bug came back ").unwrap();
        assert!(!reopened.completed);
        assert!(reopened.completed_at.is_none());
        assert_eq!(reopened.comments.len(), 1);
        assert_eq!(reopened.comments[0].author, "Erno");
        assert_eq!(reopened.comments[0].body, "Bug came back");
        assert_eq!(db.get_task(id).unwrap(), reopened);
    }

    #[test]
    fn groups_and_sorts_open_and_completed_tasks() {
        let (_dir, db) = test_db();

        let p = db
            .create_project(CreateProjectInput {
                name: "Sorting".into(),
            })
            .unwrap();

        {
            let conn = db.conn.lock().unwrap();
            let rows = [
                (p.id, "Open oldest", 0, "2026-01-01T10:00:00Z", None),
                (p.id, "Open newest", 0, "2026-01-03T10:00:00Z", None),
                (p.id, "Open middle", 0, "2026-01-02T10:00:00Z", None),
                (
                    p.id,
                    "Done early",
                    1,
                    "2026-01-05T10:00:00Z",
                    Some("2026-01-10T10:00:00Z"),
                ),
                (
                    p.id,
                    "Done latest",
                    1,
                    "2026-01-01T08:00:00Z",
                    Some("2026-01-12T10:00:00Z"),
                ),
                (
                    p.id,
                    "Done null fallback",
                    1,
                    "2026-01-11T10:00:00Z",
                    None,
                ),
            ];
            for (project_id, title, completed, created_at, completed_at) in rows {
                conn.execute(
                    "INSERT INTO tasks (project_id, title, description, completed, created_at, completed_at)
                     VALUES (?1, ?2, '', ?3, ?4, ?5)",
                    params![project_id, title, completed, created_at, completed_at],
                )
                .unwrap();
            }
        }

        let all_titles: Vec<String> = db
            .list_tasks(None, None, None)
            .unwrap()
            .into_iter()
            .map(|t| t.title)
            .collect();
        assert_eq!(
            all_titles,
            vec![
                "Open newest",
                "Open middle",
                "Open oldest",
                "Done latest",
                "Done null fallback",
                "Done early",
            ]
        );

        let open_titles: Vec<String> = db
            .list_tasks(Some(false), None, None)
            .unwrap()
            .into_iter()
            .map(|t| t.title)
            .collect();
        assert_eq!(open_titles, vec!["Open newest", "Open middle", "Open oldest"]);

        let done_titles: Vec<String> = db
            .list_tasks(Some(true), None, None)
            .unwrap()
            .into_iter()
            .map(|t| t.title)
            .collect();
        assert_eq!(
            done_titles,
            vec!["Done latest", "Done null fallback", "Done early"]
        );
    }

    #[test]
    fn reorders_open_tasks_and_puts_new_and_reopened_ones_first() {
        let (_dir, db) = test_db();
        let create = |title: &str, project: &str| {
            db.create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: title.into(),
                description: String::new(),
                project: Some(ProjectRef::Name(project.into())),
                project_id: None,
            })
            .unwrap()
            .id
        };
        let order = || -> Vec<i64> {
            db.list_tasks(Some(false), None, None)
                .unwrap()
                .into_iter()
                .map(|t| t.id)
                .collect()
        };

        let a = create("a", "One");
        let b = create("b", "Two");
        let c = create("c", "One");
        let d = create("d", "Two");
        assert_eq!(order(), vec![d, c, b, a]);

        db.reorder_tasks(&[a, b, c, d]).unwrap();
        assert_eq!(order(), vec![a, b, c, d]);

        // A project view only lists its own tasks; the others keep their places.
        db.reorder_tasks(&[c, a, a, 999]).unwrap();
        assert_eq!(order(), vec![c, b, a, d]);

        let e = create("e", "One");
        assert_eq!(order(), vec![e, c, b, a, d]);

        db.update_task(
            a,
            UpdateTaskInput {
                completed: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        db.reorder_tasks(&[a, d, e]).unwrap();
        assert_eq!(order(), vec![d, c, b, e]);

        db.reopen_task(
            a,
            ReopenTaskInput {
                author: String::new(),
                comment: "again".into(),
            },
        )
        .unwrap();
        assert_eq!(order(), vec![a, d, c, b, e]);
    }

    #[test]
    fn revision_increments_on_every_mutation() {
        let (_dir, db) = test_db();
        let r0 = db.revision().unwrap();

        let p = db
            .create_project(CreateProjectInput {
                name: "Live".into(),
            })
            .unwrap();
        let r1 = db.revision().unwrap();
        assert!(r1 > r0);

        let t = db
            .create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "Initial".into(),
                description: String::new(),
                project: Some(ProjectRef::Id(p.id)),
                project_id: None,
            })
            .unwrap();
        let r2 = db.revision().unwrap();
        assert!(r2 > r1);

        db.update_task(
            t.id,
            UpdateTaskInput {
                title: Some("Edited".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let r3 = db.revision().unwrap();
        assert!(r3 > r2);

        db.delete_task(t.id).unwrap();
        let r4 = db.revision().unwrap();
        assert!(r4 > r3);

        db.delete_project(&p.id.to_string()).unwrap();
        let r5 = db.revision().unwrap();
        assert!(r5 > r4);
    }

    #[test]
    fn migrates_v1_database_with_existing_tasks() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("legacy.db");

        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE tasks (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    title TEXT NOT NULL,
                    description TEXT NOT NULL DEFAULT '',
                    completed INTEGER NOT NULL DEFAULT 0 CHECK (completed IN (0, 1)),
                    created_at TEXT NOT NULL
                );
                INSERT INTO tasks (title, description, completed, created_at)
                VALUES ('Legacy task', 'Before projects', 0, '2026-01-01T00:00:00Z');
                PRAGMA user_version = 1;",
            )
            .unwrap();
        }

        let db = Database::open(&path).unwrap();
        assert_eq!(db.schema_version().unwrap(), 11);
        let tasks = db.list_tasks(None, None, None).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].title, "Legacy task");
        assert_eq!(tasks[0].project_name, DEFAULT_PROJECT_NAME);
        assert_eq!(tasks[0].task_type, TaskType::Task);
        assert_eq!(tasks[0].severity, Severity::Med);
    }

    #[test]
    fn upgrading_from_v8_keeps_tasks_and_accepts_inserts_from_older_binaries() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("tasks.db");
        let old_insert = "INSERT INTO tasks (project_id, title, description, completed, created_at, completed_at)
                          VALUES (1, 'Old', 'Body', 1, '2026-01-01T00:00:00Z', '2026-01-02T00:00:00Z')";

        // Rewind a fresh database to the version 8 schema.
        drop(Database::open(&path).unwrap());
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "ALTER TABLE tasks DROP COLUMN type;
                 ALTER TABLE tasks DROP COLUMN severity;
                 ALTER TABLE tasks DROP COLUMN created_by;
                 ALTER TABLE tasks DROP COLUMN created_via_api;
                 ALTER TABLE tasks DROP COLUMN edited_via_api;
                 ALTER TABLE comments DROP COLUMN via_api;
                 PRAGMA user_version = 8;",
            )
            .unwrap();
            conn.execute(old_insert, []).unwrap();
        }

        let db = Database::open(&path).unwrap();
        let task = db.get_task(1).unwrap();
        assert_eq!(task.created_by, "");
        assert_eq!(task.title, "Old");
        assert_eq!(task.description, "Body");
        assert_eq!(task.completed_at.as_deref(), Some("2026-01-02T00:00:00Z"));
        assert_eq!((task.task_type, task.severity), (TaskType::Task, Severity::Med));

        db.conn.lock().unwrap().execute(old_insert, []).unwrap();
        let task = db.get_task(2).unwrap();
        assert_eq!((task.task_type, task.severity), (TaskType::Task, Severity::Med));
    }

    #[test]
    fn marks_what_was_written_through_the_api() {
        let (_dir, web) = test_db();
        let api = web.clone().via_api();
        let new_task = || CreateTaskInput {
            author: String::new(),
            task_type: None,
            severity: None,
            title: "t".into(),
            description: String::new(),
            project: None,
            project_id: None,
        };
        let comment = || CreateCommentInput {
            author: String::new(),
            body: "b".into(),
        };
        let complete = || UpdateTaskInput {
            completed: Some(true),
            ..Default::default()
        };
        let marks = |id: i64| {
            let task = web.get_task(id).unwrap();
            (task.created_via_api, task.edited_via_api)
        };

        let by_web = web.create_task(new_task()).unwrap().id;
        let by_api = api.create_task(new_task()).unwrap().id;
        assert_eq!(marks(by_web), (false, false));
        assert_eq!(marks(by_api), (true, false));

        // The latest edit decides, and the creation mark stays.
        api.update_task(by_web, complete()).unwrap();
        assert_eq!(marks(by_web), (false, true));
        web.update_task(by_web, complete()).unwrap();
        assert_eq!(marks(by_web), (false, false));

        api.reopen_task(
            by_web,
            ReopenTaskInput {
                author: String::new(),
                comment: "again".into(),
            },
        )
        .unwrap();
        assert_eq!(marks(by_web), (false, true));
        web.mark_edited(by_web).unwrap();
        assert_eq!(marks(by_web), (false, false));

        api.add_comment(by_api, comment()).unwrap();
        web.add_comment(by_api, comment()).unwrap();
        let sources: Vec<bool> = web
            .list_comments(by_api)
            .unwrap()
            .iter()
            .map(|c| c.via_api)
            .collect();
        assert_eq!(sources, vec![true, false]);
    }

    #[test]
    fn records_and_keeps_the_task_creator() {
        let (_dir, db) = test_db();
        let input: CreateTaskInput =
            serde_json::from_str(r#"{"title": "t", "author": "  Erno "}"#).unwrap();
        let task = db.create_task(input).unwrap();
        assert_eq!(task.created_by, "Erno");

        let edited = db
            .update_task(
                task.id,
                UpdateTaskInput {
                    title: Some("Edited".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(edited.created_by, "Erno");
        assert_eq!(db.list_tasks(None, None, Some("erno")).unwrap(), vec![edited]);
    }

    #[test]
    fn stores_and_edits_type_and_severity() {
        let (_dir, db) = test_db();
        let created = db
            .create_task(CreateTaskInput {
                author: String::new(),
                title: "Crash".into(),
                description: String::new(),
                task_type: Some(TaskType::Bug),
                severity: Some(Severity::Showstopper),
                project: None,
                project_id: None,
            })
            .unwrap();
        assert_eq!(db.get_task(created.id).unwrap(), created);

        // An update that leaves them out keeps them.
        let renamed = db
            .update_task(
                created.id,
                UpdateTaskInput {
                    title: Some("Crash on start".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(renamed.task_type, TaskType::Bug);
        assert_eq!(renamed.severity, Severity::Showstopper);

        let changed = db
            .update_task(
                created.id,
                UpdateTaskInput {
                    task_type: Some(TaskType::Task),
                    severity: Some(Severity::Low),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!((changed.task_type, changed.severity), (TaskType::Task, Severity::Low));
        assert_eq!(db.list_tasks(None, None, None).unwrap()[0], changed);
    }

    #[test]
    fn project_crud_and_restrict_delete() {
        let (_dir, db) = test_db();

        let proj = db
            .create_project(CreateProjectInput {
                name: "Void Drifter".into(),
            })
            .unwrap();
        assert_eq!(proj.name, "Void Drifter");

        // Case-insensitive uniqueness
        assert!(matches!(
            db.create_project(CreateProjectInput {
                name: "void drifter".into(),
            }),
            Err(DbError::ProjectAlreadyExists(_))
        ));

        let same = db.get_or_create_project_by_name("VOID DRIFTER").unwrap();
        assert_eq!(same.id, proj.id);

        // Assign task and confirm delete is restricted
        let task = db
            .create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "Ship steering".into(),
                description: String::new(),
                project: Some(ProjectRef::Id(proj.id)),
                project_id: None,
            })
            .unwrap();
        assert_eq!(task.project_name, "Void Drifter");

        assert!(matches!(
            db.delete_project(&proj.id.to_string()),
            Err(DbError::ProjectHasTasks(_))
        ));

        db.delete_task(task.id).unwrap();
        db.delete_project("void drifter").unwrap();
        assert!(matches!(
            db.delete_project("void drifter"),
            Err(DbError::ProjectNotFound(_))
        ));
    }

    #[test]
    fn crud_moving_and_filtering_work() {
        let (_dir, db) = test_db();

        let t1 = db
            .create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "First task".into(),
                description: "Details".into(),
                project: None,
                project_id: None,
            })
            .unwrap();
        assert_eq!(t1.key, "TASK-1");
        assert_eq!(t1.project_name, DEFAULT_PROJECT_NAME);
        assert!(!t1.completed);

        let t2 = db
            .create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "Second task".into(),
                description: String::new(),
                project: Some(ProjectRef::Name("Storysmith Tasks".into())),
                project_id: None,
            })
            .unwrap();
        assert_eq!(t2.key, "TASK-2");
        assert_eq!(t2.project_name, "Storysmith Tasks");

        let all = db.list_tasks(None, None, None).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, t2.id);

        let by_project = db
            .list_tasks(None, Some(&ProjectRef::Name("storysmith tasks".into())), None)
            .unwrap();
        assert_eq!(by_project.len(), 1);
        assert_eq!(by_project[0].id, t2.id);

        // Move t1 to Storysmith Tasks and complete it
        let updated = db
            .update_task(
                t1.id,
                UpdateTaskInput {
                    title: Some("Updated first".into()),
                    description: None,
                    task_type: None,
                    severity: None,
                    completed: Some(true),
                    project: Some(ProjectRef::Name("Storysmith Tasks".into())),
                    project_id: None,
                },
            )
            .unwrap();
        assert_eq!(updated.title, "Updated first");
        assert_eq!(updated.description, "Details");
        assert!(updated.completed);
        assert_eq!(updated.project_id, t2.project_id);

        let open_storysmith = db
            .list_tasks(Some(false), Some(&ProjectRef::Id(t2.project_id)), None)
            .unwrap();
        assert_eq!(open_storysmith.len(), 1);
        assert_eq!(open_storysmith[0].id, t2.id);

        let completed = db.list_tasks(Some(true), None, None).unwrap();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].id, t1.id);

        db.delete_task(t1.id).unwrap();
        assert!(matches!(db.get_task(t1.id), Err(DbError::NotFound(_))));
        assert!(matches!(db.delete_task(t1.id), Err(DbError::NotFound(_))));
    }

    #[test]
    fn search_finds_a_task_by_its_number_or_key() {
        let (_dir, db) = test_db();
        for _ in 0..12 {
            db.create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "plain".into(),
                description: String::new(),
                project: None,
                project_id: None,
            })
            .unwrap();
        }
        let found = |q: &str| -> Vec<i64> {
            db.list_tasks(None, None, Some(q))
                .unwrap()
                .into_iter()
                .map(|t| t.id)
                .collect()
        };
        // Exactly that task, so TASK-1 does not also bring up TASK-10 to TASK-12.
        assert_eq!(found("1"), vec![1]);
        assert_eq!(found("TASK-1"), vec![1]);
        assert_eq!(found(" task-12 "), vec![12]);
        assert!(found("TASK-99").is_empty());
    }

    #[test]
    fn searches_tasks_by_title_description_and_comments_case_insensitively() {
        let (_dir, db) = test_db();

        let t_title = db
            .create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "Ääkköset otsikossa".into(),
                description: "Tavallinen kuvaus".into(),
                project: Some(ProjectRef::Name("Alpha".into())),
                project_id: None,
            })
            .unwrap();

        let t_desc = db
            .create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "Toinen tehtävä".into(),
                description: "Sisältää HAKUSANA kuvauksessa".into(),
                project: Some(ProjectRef::Name("Alpha".into())),
                project_id: None,
            })
            .unwrap();

        let t_comment = db
            .create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "Kolmas tehtävä".into(),
                description: String::new(),
                project: Some(ProjectRef::Name("Beta".into())),
                project_id: None,
            })
            .unwrap();
        db.add_comment(
            t_comment.id,
            CreateCommentInput {
                author: "Erno".into(),
                body: "Kommentissa mainittu hakusana ja Öljy".into(),
            },
        )
        .unwrap();

        db.update_task(
            t_desc.id,
            UpdateTaskInput {
                completed: Some(true),
                ..Default::default()
            },
        )
        .unwrap();

        // Matches title with Unicode case-insensitivity (ä/Ä).
        let by_title = db.list_tasks(None, None, Some("ääkköset")).unwrap();
        assert_eq!(by_title.len(), 1);
        assert_eq!(by_title[0].id, t_title.id);

        // Matches description and comment body across projects.
        let by_keyword: Vec<i64> = db
            .list_tasks(None, None, Some("  hakusana  "))
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(by_keyword, vec![t_comment.id, t_desc.id]);

        // Matches Unicode in comment body (ö/Ö).
        let by_comment_unicode = db.list_tasks(None, None, Some("öljy")).unwrap();
        assert_eq!(by_comment_unicode.len(), 1);
        assert_eq!(by_comment_unicode[0].id, t_comment.id);

        // Combines with completed and project filters.
        let open_only = db.list_tasks(Some(false), None, Some("hakusana")).unwrap();
        assert_eq!(open_only.len(), 1);
        assert_eq!(open_only[0].id, t_comment.id);

        let alpha_only = db
            .list_tasks(None, Some(&ProjectRef::Name("Alpha".into())), Some("hakusana"))
            .unwrap();
        assert_eq!(alpha_only.len(), 1);
        assert_eq!(alpha_only[0].id, t_desc.id);

        // Blank search returns all tasks.
        let blank = db.list_tasks(None, None, Some("   ")).unwrap();
        assert_eq!(blank.len(), 3);

        // Non-matching search returns empty.
        let none = db.list_tasks(None, None, Some("ei-loydy")).unwrap();
        assert!(none.is_empty());
    }

    #[test]
    fn rejects_empty_title_on_create_and_update() {
        let (_dir, db) = test_db();
        assert!(matches!(
            db.create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "   ".into(),
                description: String::new(),
                project: None,
                project_id: None,
            }),
            Err(DbError::Model(ModelError::EmptyTitle))
        ));

        let t = db
            .create_task(CreateTaskInput {
                author: String::new(),
                task_type: None,
                severity: None,
                title: "Valid".into(),
                description: String::new(),
                project: None,
                project_id: None,
            })
            .unwrap();
        assert!(matches!(
            db.update_task(
                t.id,
                UpdateTaskInput {
                    title: Some("".into()),
                    ..Default::default()
                }
            ),
            Err(DbError::Model(ModelError::EmptyTitle))
        ));
    }
}
