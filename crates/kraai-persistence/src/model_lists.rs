use crate::database::Database;
use color_eyre::eyre::Result;
use kraai_types::ProviderId;
use rusqlite::{OptionalExtension, params};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelListVersion {
    pub source: String,
    pub fetched_at: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredModelList {
    pub version: ModelListVersion,
    pub data: serde_json::Value,
}

#[derive(Clone)]
pub struct SqliteModelListStore {
    database: Database,
}

impl SqliteModelListStore {
    pub(crate) fn with_database(database: Database) -> Self {
        Self { database }
    }

    pub async fn versions(&self) -> Result<BTreeMap<ProviderId, ModelListVersion>> {
        self.database
            .read(|connection, _| {
                let mut statement = connection.prepare_cached(
                    "SELECT provider_id, source, fetched_at FROM model_lists WHERE data IS NOT NULL",
                )?;
                let rows = statement.query_map([], |row| {
                    Ok((
                        ProviderId::new(row.get::<_, String>(0)?),
                        ModelListVersion {
                            source: row.get(1)?,
                            fetched_at: row.get(2)?,
                        },
                    ))
                })?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    pub async fn read(&self, provider: &ProviderId) -> Result<Option<StoredModelList>> {
        let provider = provider.to_string();
        self.database
            .read(move |connection, _| {
                let row = connection
                    .query_row(
                        "SELECT source, fetched_at, data FROM model_lists
                         WHERE provider_id = ?1 AND data IS NOT NULL",
                        [provider],
                        |row| {
                            Ok((
                                ModelListVersion {
                                    source: row.get(0)?,
                                    fetched_at: row.get(1)?,
                                },
                                row.get::<_, String>(2)?,
                            ))
                        },
                    )
                    .optional()?;
                row.map(|(version, data)| {
                    Ok(StoredModelList {
                        version,
                        data: serde_json::from_str(&data)?,
                    })
                })
                .transpose()
            })
            .await
    }

    pub async fn claim(
        &self,
        provider: &ProviderId,
        seen: Option<&ModelListVersion>,
        now: i64,
        until: i64,
    ) -> Result<bool> {
        let seen = seen.map_or((String::new(), 0), |seen| {
            (seen.source.clone(), seen.fetched_at)
        });
        self.claim_row(provider, Some(seen), now, until).await
    }

    pub async fn claim_any_version(
        &self,
        provider: &ProviderId,
        now: i64,
        until: i64,
    ) -> Result<bool> {
        self.claim_row(provider, None, now, until).await
    }

    async fn claim_row(
        &self,
        provider: &ProviderId,
        seen: Option<(String, i64)>,
        now: i64,
        until: i64,
    ) -> Result<bool> {
        let provider = provider.to_string();
        let (source, fetched_at) = seen.unzip();
        self.database
            .transaction(move |connection, _| {
                let changed = connection.execute(
                    "INSERT INTO model_lists (provider_id, claimed_until) VALUES (?1, ?3)
                     ON CONFLICT(provider_id) DO UPDATE SET claimed_until = excluded.claimed_until
                     WHERE model_lists.claimed_until <= ?2
                         AND (?4 IS NULL
                             OR (model_lists.source = ?4 AND model_lists.fetched_at = ?5))",
                    params![provider, now, until, source, fetched_at],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    pub async fn renew(
        &self,
        provider: &ProviderId,
        claimed_until: i64,
        until: i64,
    ) -> Result<bool> {
        let provider = provider.to_string();
        self.database
            .transaction(move |connection, _| {
                let changed = connection.execute(
                    "UPDATE model_lists SET claimed_until = ?3
                     WHERE provider_id = ?1 AND claimed_until = ?2",
                    params![provider, claimed_until, until],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    pub async fn release(&self, provider: &ProviderId, claimed_until: i64) -> Result<()> {
        let provider = provider.to_string();
        self.database
            .transaction(move |connection, _| {
                connection.execute(
                    "UPDATE model_lists SET claimed_until = 0
                     WHERE provider_id = ?1 AND claimed_until = ?2",
                    params![provider, claimed_until],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn save(
        &self,
        provider: &ProviderId,
        claimed_until: i64,
        version: &ModelListVersion,
        data: &serde_json::Value,
    ) -> Result<Option<ModelListVersion>> {
        let provider = provider.to_string();
        let ModelListVersion { source, fetched_at } = version.clone();
        let data = serde_json::to_string(data)?;
        self.database
            .transaction(move |connection, _| {
                let fetched_at = connection
                    .query_row(
                        "UPDATE model_lists SET source = ?2,
                             fetched_at = MAX(?3, fetched_at + 1), data = ?4
                         WHERE provider_id = ?1 AND claimed_until = ?5
                         RETURNING fetched_at",
                        params![provider, source, fetched_at, data, claimed_until],
                        |row| row.get(0),
                    )
                    .optional()?;
                Ok(fetched_at.map(|fetched_at| ModelListVersion { source, fetched_at }))
            })
            .await
    }
}

#[cfg(test)]
mod tests;
