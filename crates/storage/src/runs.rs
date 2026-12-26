//! Corridas de sincronización (`sync_runs`).

use rusqlite::{params, OptionalExtension};

use crate::models::SyncRunRecord;
use crate::{invalid_value, Database, Result};
use soniq_core::SyncRunStatus;

impl Database {
    /// Abre una corrida en estado `running` y devuelve su id.
    pub fn start_sync_run(&self, dry_run: bool, started_at: i64) -> Result<i64> {
        self.connection().execute(
            "INSERT INTO sync_runs (started_at, finished_at, dry_run, status, summary_json) \
             VALUES (?1, NULL, ?2, ?3, NULL)",
            params![started_at, dry_run as i64, SyncRunStatus::Running.as_str()],
        )?;
        Ok(self.connection().last_insert_rowid())
    }

    /// Cierra una corrida con su estado terminal y resumen JSON.
    pub fn finish_sync_run(
        &self,
        run_id: i64,
        status: SyncRunStatus,
        finished_at: i64,
        summary_json: Option<&str>,
    ) -> Result<bool> {
        let changed = self.connection().execute(
            "UPDATE sync_runs SET status = ?2, finished_at = ?3, summary_json = ?4 WHERE id = ?1",
            params![run_id, status.as_str(), finished_at, summary_json],
        )?;
        Ok(changed > 0)
    }

    /// Obtiene una corrida por id.
    pub fn get_sync_run(&self, run_id: i64) -> Result<Option<SyncRunRecord>> {
        Ok(self
            .connection()
            .query_row(
                "SELECT id, started_at, finished_at, dry_run, status, summary_json \
                 FROM sync_runs WHERE id = ?1",
                [run_id],
                |row| {
                    let status: String = row.get("status")?;
                    Ok(SyncRunRecord {
                        id: row.get("id")?,
                        started_at: row.get("started_at")?,
                        finished_at: row.get("finished_at")?,
                        dry_run: row.get::<_, i64>("dry_run")? != 0,
                        status: status
                            .parse::<SyncRunStatus>()
                            .map_err(|_| invalid_value("status", &status))?,
                        summary_json: row.get("summary_json")?,
                    })
                },
            )
            .optional()?)
    }
}
