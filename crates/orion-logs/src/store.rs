//! Object store trait and in-memory test double.

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use orion_contracts::error::{ErrorEnvelope, Result};

/// Outcome of a conditional put that must not overwrite a different body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutOutcome {
    Created,
    Exists,
}

/// Byte-addressable object storage used for log chunks and manifests.
#[async_trait]
pub trait ObjectStore: Send + Sync {
    async fn put_if_absent(&self, key: &str, body: &[u8]) -> Result<PutOutcome>;
    async fn get(&self, key: &str) -> Result<Vec<u8>>;
    async fn head_object(&self, key: &str) -> Result<()>;
    async fn delete(&self, key: &str) -> Result<()>;
}

/// In-memory store for unit and ignored tests. Not a durable truth source.
pub struct MemoryObjectStore {
    objects: Mutex<HashMap<String, Vec<u8>>>,
    head_error: Mutex<Option<ErrorEnvelope>>,
}

impl MemoryObjectStore {
    pub fn new() -> Self {
        Self {
            objects: Mutex::new(HashMap::new()),
            head_error: Mutex::new(None),
        }
    }

    pub fn set_head_error(&self, error: Option<ErrorEnvelope>) {
        *self
            .head_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = error;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Vec<u8>>> {
        self.objects
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Default for MemoryObjectStore {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ObjectStore for MemoryObjectStore {
    async fn put_if_absent(&self, key: &str, body: &[u8]) -> Result<PutOutcome> {
        let mut objects = self.lock();
        if objects.contains_key(key) {
            return Ok(PutOutcome::Exists);
        }
        objects.insert(key.to_owned(), body.to_vec());
        Ok(PutOutcome::Created)
    }

    async fn get(&self, key: &str) -> Result<Vec<u8>> {
        let objects = self.lock();
        objects.get(key).cloned().ok_or_else(|| {
            ErrorEnvelope::new(
                ErrorEnvelope::NOT_FOUND,
                "object was not found in memory store",
            )
        })
    }

    async fn head_object(&self, key: &str) -> Result<()> {
        if let Some(error) = self
            .head_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        {
            return Err(error);
        }
        if self.lock().contains_key(key) {
            Ok(())
        } else {
            Err(ErrorEnvelope::new(
                ErrorEnvelope::NOT_FOUND,
                "object was not found",
            ))
        }
    }

    async fn delete(&self, key: &str) -> Result<()> {
        let mut objects = self.lock();
        objects.remove(key);
        Ok(())
    }
}

#[async_trait]
impl<T: ObjectStore + ?Sized> ObjectStore for std::sync::Arc<T> {
    async fn put_if_absent(&self, key: &str, body: &[u8]) -> Result<PutOutcome> {
        (**self).put_if_absent(key, body).await
    }

    async fn get(&self, key: &str) -> Result<Vec<u8>> {
        (**self).get(key).await
    }

    async fn head_object(&self, key: &str) -> Result<()> {
        (**self).head_object(key).await
    }

    async fn delete(&self, key: &str) -> Result<()> {
        (**self).delete(key).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use orion_contracts::error::ErrorEnvelope;

    use super::{MemoryObjectStore, ObjectStore, PutOutcome};

    #[tokio::test]
    async fn arc_dyn_object_store_delegates_all_operations()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let store: Arc<dyn ObjectStore> = Arc::new(MemoryObjectStore::new());
        let key = "environment/e/build/a/log/1.json";

        assert_eq!(
            store.put_if_absent(key, b"alpha").await?,
            PutOutcome::Created
        );
        assert_eq!(store.put_if_absent(key, b"beta").await?, PutOutcome::Exists);
        store.head_object(key).await?;
        assert_eq!(store.get(key).await?, b"alpha");
        store.delete(key).await?;
        let missing = store.get(key).await;
        assert!(matches!(
            missing,
            Err(ref err) if err.code() == ErrorEnvelope::NOT_FOUND
        ));
        Ok(())
    }
}
