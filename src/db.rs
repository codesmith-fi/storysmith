use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Row, params};
use thiserror::Error;

use crate::model::{CreateTaskInput, ModelError, Task, UpdateTaskInput};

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

        let migrations: &[(i64, &str)] = &[(
            1,
            "CREATE TABLE IF NOT EXISTS tasks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                title TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                completed INTEGER NOT NULL DEFAULT 0 CHECK (completed IN (0, 1)),
                created_at TEXT NOT NULL
            );",
        )];

        for &(version, sql) in migrations {
            if current_version < version {
                let tx = conn.transaction()?;
                tx.execute_batch(sql)?;
                tx.execute_batch(&format!("PRAGMA user_version = {version};"))?;
                tx.commit()?;
            }
        }

        Ok(())
    }

    #[cfg(test)]
    pub fn schema_version(&self) -> Result<i64, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let version: i64 = conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
        Ok(version)
    }

    #[cfg(test)]
    pub fn journal_mode(&self) -> Result<String, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode)
    }

    pub fn create_task(&self, input: CreateTaskInput) -> Result<Task, DbError> {
        let (title, description) = input.validate()?;
        let created_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;

        conn.execute(
            "INSERT INTO tasks (title, description, completed, created_at)
             VALUES (?1, ?2, 0, ?3)",
            params![title, description, created_at],
        )?;
        let id = conn.last_insert_rowid();

        Ok(Task {
            id,
            key: Task::format_key(id),
            title,
            description,
            completed: false,
            created_at,
        })
    }

    pub fn list_tasks(&self, completed: Option<bool>) -> Result<Vec<Task>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let mut tasks = Vec::new();

        match completed {
            Some(flag) => {
                let mut stmt = conn.prepare(
                    "SELECT id, title, description, completed, created_at
                     FROM tasks
                     WHERE completed = ?1
                     ORDER BY id DESC",
                )?;
                let rows = stmt.query_map(params![flag as i64], row_to_task)?;
                for row in rows {
                    tasks.push(row?);
                }
            }
            None => {
                let mut stmt = conn.prepare(
                    "SELECT id, title, description, completed, created_at
                     FROM tasks
                     ORDER BY id DESC",
                )?;
                let rows = stmt.query_map([], row_to_task)?;
                for row in rows {
                    tasks.push(row?);
                }
            }
        }

        Ok(tasks)
    }

    pub fn get_task(&self, id: i64) -> Result<Task, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        conn.query_row(
            "SELECT id, title, description, completed, created_at
             FROM tasks
             WHERE id = ?1",
            params![id],
            row_to_task,
        )
        .optional()?
        .ok_or(DbError::NotFound(id))
    }

    pub fn update_task(&self, id: i64, input: UpdateTaskInput) -> Result<Task, DbError> {
        let (title, description, completed) = input.validate()?;
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;

        let existing = conn
            .query_row(
                "SELECT id, title, description, completed, created_at
                 FROM tasks
                 WHERE id = ?1",
                params![id],
                row_to_task,
            )
            .optional()?
            .ok_or(DbError::NotFound(id))?;

        let new_title = title.unwrap_or(existing.title);
        let new_description = description.unwrap_or(existing.description);
        let new_completed = completed.unwrap_or(existing.completed);

        conn.execute(
            "UPDATE tasks
             SET title = ?1, description = ?2, completed = ?3
             WHERE id = ?4",
            params![new_title, new_description, new_completed as i64, id],
        )?;

        Ok(Task {
            id,
            key: Task::format_key(id),
            title: new_title,
            description: new_description,
            completed: new_completed,
            created_at: existing.created_at,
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

fn row_to_task(row: &Row<'_>) -> rusqlite::Result<Task> {
    let id: i64 = row.get(0)?;
    let completed_int: i64 = row.get(3)?;
    Ok(Task {
        id,
        key: Task::format_key(id),
        title: row.get(1)?,
        description: row.get(2)?,
        completed: completed_int != 0,
        created_at: row.get(4)?,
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
        assert_eq!(db.schema_version().unwrap(), 1);
        drop(db);

        let reopened = Database::open(&path).unwrap();
        assert_eq!(reopened.schema_version().unwrap(), 1);
    }

    #[test]
    fn crud_and_filtering_work() {
        let (_dir, db) = test_db();

        let t1 = db
            .create_task(CreateTaskInput {
                title: "First task".into(),
                description: "Details".into(),
            })
            .unwrap();
        assert_eq!(t1.key, "TASK-1");
        assert!(!t1.completed);

        let t2 = db
            .create_task(CreateTaskInput {
                title: "Second task".into(),
                description: String::new(),
            })
            .unwrap();
        assert_eq!(t2.key, "TASK-2");

        let all = db.list_tasks(None).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, t2.id);

        let fetched = db.get_task(t1.id).unwrap();
        assert_eq!(fetched, t1);

        let updated = db
            .update_task(
                t1.id,
                UpdateTaskInput {
                    title: Some("Updated first".into()),
                    description: None,
                    completed: Some(true),
                },
            )
            .unwrap();
        assert_eq!(updated.title, "Updated first");
        assert_eq!(updated.description, "Details");
        assert!(updated.completed);

        let open = db.list_tasks(Some(false)).unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id, t2.id);

        let completed = db.list_tasks(Some(true)).unwrap();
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
            }),
            Err(DbError::Model(ModelError::EmptyTitle))
        ));

        let t = db
            .create_task(CreateTaskInput {
                title: "Valid".into(),
                description: String::new(),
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
