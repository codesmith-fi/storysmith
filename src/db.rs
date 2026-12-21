use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Row, params, types::Value as SqlValue};
use thiserror::Error;

use crate::model::{
    CreateProjectInput, CreateTaskInput, ModelError, Project, ProjectRef, Task, UpdateTaskInput,
};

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
        };
        db.migrate()?;
        Ok(db)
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
        let created_at = now_iso();
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;

        let project = match project_ref {
            Some(pref) => resolve_project_conn(&conn, &pref, true)?,
            None => get_or_create_project_conn(&conn, DEFAULT_PROJECT_NAME)?,
        };

        conn.execute(
            "INSERT INTO tasks (project_id, title, description, completed, created_at, completed_at)
             VALUES (?1, ?2, ?3, 0, ?4, NULL)",
            params![project.id, title, description, created_at],
        )?;
        let id = conn.last_insert_rowid();

        Ok(Task {
            id,
            key: Task::format_key(id),
            project_id: project.id,
            project_name: project.name,
            title,
            description,
            completed: false,
            created_at,
            completed_at: None,
        })
    }

    pub fn list_tasks(
        &self,
        completed: Option<bool>,
        project: Option<&ProjectRef>,
    ) -> Result<Vec<Task>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;

        let project_filter_id = match project {
            Some(pref) => Some(resolve_project_conn(&conn, pref, false)?.id),
            None => None,
        };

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
            "SELECT t.id, t.project_id, p.name, t.title, t.description, t.completed, t.created_at, t.completed_at
             FROM tasks t
             JOIN projects p ON p.id = t.project_id
             {where_clause}
             ORDER BY
               t.completed ASC,
               CASE WHEN t.completed = 0 THEN t.created_at END DESC,
               CASE WHEN t.completed = 1 THEN COALESCE(t.completed_at, t.created_at) END DESC,
               t.id DESC"
        );

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params_vec), row_to_task)?;
        let mut tasks = Vec::new();
        for row in rows {
            tasks.push(row?);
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
        let new_title = title.unwrap_or(existing.title);
        let new_description = description.unwrap_or(existing.description);
        let new_completed = completed.unwrap_or(existing.completed);
        let (new_project_id, new_project_name) = match project_ref {
            Some(pref) => {
                let p = resolve_project_conn(&conn, &pref, true)?;
                (p.id, p.name)
            }
            None => (existing.project_id, existing.project_name),
        };

        let new_completed_at = match (existing.completed, new_completed) {
            (false, true) => Some(now_iso()),
            (true, false) => None,
            _ => existing.completed_at,
        };

        conn.execute(
            "UPDATE tasks
             SET project_id = ?1, title = ?2, description = ?3, completed = ?4, completed_at = ?5
             WHERE id = ?6",
            params![
                new_project_id,
                new_title,
                new_description,
                new_completed as i64,
                new_completed_at,
                id
            ],
        )?;

        Ok(Task {
            id,
            key: Task::format_key(id),
            project_id: new_project_id,
            project_name: new_project_name,
            title: new_title,
            description: new_description,
            completed: new_completed,
            created_at: existing.created_at,
            completed_at: new_completed_at,
        })
    }

    pub fn delete_task(&self, id: i64) -> Result<(), DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let affected = conn.execute("DELETE FROM tasks WHERE id = ?1", params![id])?;
        if affected == 0 {
            return Err(DbError::NotFound(id));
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

fn get_task_conn(conn: &Connection, id: i64) -> Result<Task, DbError> {
    conn.query_row(
        "SELECT t.id, t.project_id, p.name, t.title, t.description, t.completed, t.created_at, t.completed_at
         FROM tasks t
         JOIN projects p ON p.id = t.project_id
         WHERE t.id = ?1",
        params![id],
        row_to_task,
    )
    .optional()?
    .ok_or(DbError::NotFound(id))
}

fn row_to_project(row: &Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        created_at: row.get(2)?,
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
        assert_eq!(db.schema_version().unwrap(), 4);
        drop(db);

        let reopened = Database::open(&path).unwrap();
        assert_eq!(reopened.schema_version().unwrap(), 4);
        assert_eq!(reopened.list_projects().unwrap().len(), 1);
    }

    #[test]
    fn sets_preserves_and_clears_completed_at() {
        let (_dir, db) = test_db();
        let task = db
            .create_task(CreateTaskInput {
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
            .update_task(
                task.id,
                UpdateTaskInput {
                    completed: Some(false),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(!reopened.completed);
        assert!(reopened.completed_at.is_none());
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
            .list_tasks(None, None)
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
            .list_tasks(Some(false), None)
            .unwrap()
            .into_iter()
            .map(|t| t.title)
            .collect();
        assert_eq!(open_titles, vec!["Open newest", "Open middle", "Open oldest"]);

        let done_titles: Vec<String> = db
            .list_tasks(Some(true), None)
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
        assert_eq!(db.schema_version().unwrap(), 4);
        let tasks = db.list_tasks(None, None).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].title, "Legacy task");
        assert_eq!(tasks[0].project_name, DEFAULT_PROJECT_NAME);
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
                title: "Second task".into(),
                description: String::new(),
                project: Some(ProjectRef::Name("Storysmith Tasks".into())),
                project_id: None,
            })
            .unwrap();
        assert_eq!(t2.key, "TASK-2");
        assert_eq!(t2.project_name, "Storysmith Tasks");

        let all = db.list_tasks(None, None).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, t2.id);

        let by_project = db
            .list_tasks(None, Some(&ProjectRef::Name("storysmith tasks".into())))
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
            .list_tasks(Some(false), Some(&ProjectRef::Id(t2.project_id)))
            .unwrap();
        assert_eq!(open_storysmith.len(), 1);
        assert_eq!(open_storysmith[0].id, t2.id);

        let completed = db.list_tasks(Some(true), None).unwrap();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].id, t1.id);

        db.delete_task(t1.id).unwrap();
        assert!(matches!(db.get_task(t1.id), Err(DbError::NotFound(_))));
        assert!(matches!(db.delete_task(t1.id), Err(DbError::NotFound(_))));
    }

    #[test]
    fn rejects_empty_title_on_create_and_update() {
        let (_dir, db) = test_db();
        assert!(matches!(
            db.create_task(CreateTaskInput {
                title: "   ".into(),
                description: String::new(),
                project: None,
                project_id: None,
            }),
            Err(DbError::Model(ModelError::EmptyTitle))
        ));

        let t = db
            .create_task(CreateTaskInput {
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
