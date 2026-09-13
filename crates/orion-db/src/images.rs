use chrono::{DateTime, SecondsFormat, Utc};
use orion_contracts::ids::validate_id;
use orion_contracts::{ImageObjectKey, Result};
use serde_json::json;
use sqlx::Row;

use crate::Clock;
use crate::ids::IdGenerator;
use crate::store::{
    ImageListQuery, ImageListResult, ImageRecord, OrionDb, RegisterImage, RegisterImageResult,
    invalid_request, not_found, persist_error, unique_violation_conflict,
};
use crate::tasks::{PgTxn, insert_audit, insert_lifecycle};

const LIST_IMAGES_LIMIT_DEFAULT: u32 = 50;
const LIST_IMAGES_LIMIT_MIN: u32 = 1;
const LIST_IMAGES_LIMIT_MAX: u32 = 100;

impl<C: Clock, G: IdGenerator> OrionDb<C, G> {
    pub async fn register_image(&self, req: RegisterImage) -> Result<RegisterImageResult> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        let result = self.register_image_in_txn(&mut txn, req).await?;
        txn.commit().await.map_err(persist_error)?;
        Ok(result)
    }

    pub async fn register_image_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        req: RegisterImage,
    ) -> Result<RegisterImageResult> {
        validate_id("environment_id", &req.environment_id)?;
        validate_id("request_id", &req.request_id)?;
        validate_id("actor", &req.actor)?;
        let digest_hex = parse_digest_hex(&req.digest)?;
        if let Some(size) = req.size_bytes {
            if size < 0 {
                return Err(invalid_request("size_bytes must be >= 0"));
            }
        }
        self.ensure_environment_in_txn(txn, &req.environment_id)
            .await?;
        let now = self.now();
        let image_id = self.next_id("img");
        let key = ImageObjectKey {
            environment_id: req.environment_id.clone(),
            image_id: image_id.clone(),
            digest_hex,
        };
        let object_key = key.to_key();
        ImageObjectKey::parse(&object_key).map_err(|_| {
            invalid_request("generated image object_key is illegal or contains traversal")
        })?;
        sqlx::query(
            "INSERT INTO vm_images (
                image_id, environment_id, digest, object_key, size_bytes, enabled, created_at
             ) VALUES ($1, $2, $3, $4, $5, false, $6)",
        )
        .bind(&image_id)
        .bind(&req.environment_id)
        .bind(&req.digest)
        .bind(&object_key)
        .bind(req.size_bytes)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(|err| unique_violation_conflict(err, "image digest already exists"))?;
        insert_lifecycle(
            txn,
            &self.next_id("evt"),
            &req.environment_id,
            None,
            None,
            "image.registered",
            &json!({ "image_id": image_id, "digest": req.digest }),
            now,
        )
        .await?;
        insert_audit(
            txn,
            &self.next_id("aud"),
            &req.environment_id,
            &req.request_id,
            &req.actor,
            "image.register",
            "image",
            &image_id,
            now,
        )
        .await?;
        Ok(RegisterImageResult {
            image_id,
            object_key,
        })
    }

    pub async fn set_image_enabled(
        &self,
        environment_id: &str,
        image_id: &str,
        enabled: bool,
    ) -> Result<()> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        self.set_image_enabled_in_txn(&mut txn, environment_id, image_id, enabled)
            .await?;
        txn.commit().await.map_err(persist_error)
    }

    pub async fn set_image_enabled_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        environment_id: &str,
        image_id: &str,
        enabled: bool,
    ) -> Result<()> {
        validate_id("environment_id", environment_id)?;
        validate_id("image_id", image_id)?;
        let updated = sqlx::query(
            "UPDATE vm_images SET enabled = $3
             WHERE image_id = $1 AND environment_id = $2",
        )
        .bind(image_id)
        .bind(environment_id)
        .bind(enabled)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        if updated.rows_affected() == 0 {
            return Err(not_found("image was not found for this environment"));
        }
        Ok(())
    }

    pub async fn list_images(
        &self,
        environment_id: &str,
        query: ImageListQuery,
    ) -> Result<ImageListResult> {
        validate_id("environment_id", environment_id)?;
        let limit = query.limit.unwrap_or(LIST_IMAGES_LIMIT_DEFAULT);
        if limit < LIST_IMAGES_LIMIT_MIN || limit > LIST_IMAGES_LIMIT_MAX {
            return Err(invalid_request("image list limit must be 1..=100"));
        }
        let cursor = match query.cursor.as_deref() {
            Some(raw) => Some(parse_image_cursor(raw)?),
            None => None,
        };
        let fetch_limit = i64::from(limit) + 1;
        let rows = match cursor {
            Some((created_at, image_id)) => sqlx::query(
                "SELECT image_id, environment_id, digest, object_key, size_bytes, enabled, created_at
                 FROM vm_images
                 WHERE environment_id = $1
                   AND (created_at, image_id) < ($2, $3)
                 ORDER BY created_at DESC, image_id DESC
                 LIMIT $4",
            )
            .bind(environment_id)
            .bind(created_at)
            .bind(image_id)
            .bind(fetch_limit)
            .fetch_all(&self.pool)
            .await
            .map_err(persist_error)?,
            None => sqlx::query(
                "SELECT image_id, environment_id, digest, object_key, size_bytes, enabled, created_at
                 FROM vm_images
                 WHERE environment_id = $1
                 ORDER BY created_at DESC, image_id DESC
                 LIMIT $2",
            )
            .bind(environment_id)
            .bind(fetch_limit)
            .fetch_all(&self.pool)
            .await
            .map_err(persist_error)?,
        };
        let has_more = rows.len() as u32 > limit;
        let take = usize::min(rows.len(), limit as usize);
        let mut items = Vec::with_capacity(take);
        for row in rows.into_iter().take(take) {
            items.push(image_record(&row)?);
        }
        let next_cursor = if has_more {
            items.last().map(encode_image_cursor)
        } else {
            None
        };
        Ok(ImageListResult { items, next_cursor })
    }
}

fn parse_digest_hex(digest: &str) -> Result<String> {
    let Some(hex) = digest.strip_prefix("sha256:") else {
        return Err(invalid_request("digest must be sha256:<hex64>"));
    };
    if hex.len() != 64 || !hex.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
        return Err(invalid_request(
            "digest must be sha256 followed by 64 lowercase hex digits",
        ));
    }
    Ok(hex.to_owned())
}

fn parse_image_cursor(raw: &str) -> Result<(DateTime<Utc>, String)> {
    let Some((time_raw, image_id)) = raw.split_once('|') else {
        return Err(invalid_request("image list cursor is malformed"));
    };
    if time_raw.is_empty() || image_id.contains('|') {
        return Err(invalid_request("image list cursor is malformed"));
    }
    validate_id("image_id", image_id)?;
    let parsed = DateTime::parse_from_rfc3339(time_raw)
        .map_err(|_| invalid_request("image list cursor timestamp is illegal"))?;
    Ok((parsed.with_timezone(&Utc), image_id.to_owned()))
}

fn encode_image_cursor(item: &ImageRecord) -> String {
    format!(
        "{}|{}",
        item.created_at.to_rfc3339_opts(SecondsFormat::Nanos, true),
        item.image_id
    )
}

fn image_record(row: &sqlx::postgres::PgRow) -> Result<ImageRecord> {
    Ok(ImageRecord {
        image_id: row.try_get("image_id").map_err(persist_error)?,
        environment_id: row.try_get("environment_id").map_err(persist_error)?,
        digest: row.try_get("digest").map_err(persist_error)?,
        object_key: row.try_get("object_key").map_err(persist_error)?,
        size_bytes: row.try_get("size_bytes").map_err(persist_error)?,
        enabled: row.try_get("enabled").map_err(persist_error)?,
        created_at: row.try_get("created_at").map_err(persist_error)?,
    })
}
