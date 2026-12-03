use std::{collections::HashMap, path::PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::providers::AuthProviderConfig;

use super::user_info::AccountData;

pub type AuthProviderId = Uuid;
pub type AccountKey = (AuthProviderId, Uuid);

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct StorageAccountEntry {
    pub provider_id: AuthProviderId,
    #[serde(flatten)]
    pub auth_data: AccountData,
}

impl StorageAccountEntry {
    pub fn key(&self) -> AccountKey {
        (self.provider_id, self.auth_data.user_info.uuid)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AuthStorageData {
    providers: HashMap<AuthProviderId, AuthProviderConfig>,
    accounts: Vec<StorageAccountEntry>,
}

pub struct AuthStorage {
    disk_path: PathBuf,
    storage: AuthStorageData,
}

#[derive(thiserror::Error, Debug)]
pub enum AuthStorageError {
    #[error("failed to read auth storage from disk: {0}")]
    ReadIo(#[source] std::io::Error),
    #[error("failed to parse auth storage JSON: {0}")]
    ParseJson(#[from] serde_json::Error),
    #[error("auth storage JSON root must be an object")]
    InvalidRootType,
    #[error("failed to write auth storage JSON to disk: {0}")]
    WriteIo(#[source] std::io::Error),
}

impl AuthStorage {
    pub fn empty(auth_data_path: PathBuf) -> Self {
        Self {
            disk_path: auth_data_path,
            storage: AuthStorageData {
                providers: HashMap::new(),
                accounts: Vec::new(),
            },
        }
    }

    pub async fn load(auth_data_path: PathBuf) -> Result<Self, AuthStorageError> {
        let str_data = match tokio::fs::read_to_string(&auth_data_path).await {
            Ok(data) => Some(data),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(AuthStorageError::ReadIo(e)),
        };
        let value = if let Some(str_data) = str_data {
            serde_json::from_str(&str_data)?
        } else {
            json!({})
        };
        let value_object = value.as_object().ok_or(AuthStorageError::InvalidRootType)?;
        let storage = if value_object.is_empty() {
            AuthStorageData {
                providers: HashMap::new(),
                accounts: Vec::new(),
            }
        } else {
            serde_json::from_value(value)?
        };

        Ok(Self {
            storage,
            disk_path: auth_data_path,
        })
    }

    /// Merge old account duplicates
    pub async fn merge_duplicates(&mut self) -> Result<(), AuthStorageError> {
        let mut seen = std::collections::HashSet::new();
        let mut accounts = std::mem::take(&mut self.storage.accounts);
        let before = accounts.len();
        accounts.reverse();
        accounts.retain(|entry| seen.insert(entry.key()));
        accounts.reverse();
        let merged = accounts.len() != before;
        self.storage.accounts = accounts;
        if merged {
            self.save().await?;
        }
        Ok(())
    }

    pub fn find_by_username(&self, provider_id: AuthProviderId, username: &str) -> Option<Uuid> {
        self.storage
            .accounts
            .iter()
            .rev()
            .find(|entry| {
                entry.provider_id == provider_id && entry.auth_data.user_info.username == username
            })
            .map(|entry| entry.auth_data.user_info.uuid)
    }

    async fn save(&self) -> Result<(), AuthStorageError> {
        let auth_data_str = serde_json::to_string(&self.storage)?;
        utils::files::write_file_atomic(&self.disk_path, auth_data_str.as_bytes())
            .await
            .map_err(AuthStorageError::WriteIo)?;
        Ok(())
    }

    pub fn get_provider(&self, auth_provider_id: AuthProviderId) -> Option<&AuthProviderConfig> {
        self.storage.providers.get(&auth_provider_id)
    }

    pub async fn insert_account(
        &mut self,
        provider_spec: &AuthProviderConfig,
        auth_data: AccountData,
    ) -> Result<AccountKey, AuthStorageError> {
        let provider_id = self
            .storage
            .providers
            .iter()
            .find(|(_, config)| *config == provider_spec)
            .map(|(&id, _)| id)
            .unwrap_or_else(|| {
                let new_id = Uuid::new_v4();
                self.storage.providers.insert(new_id, provider_spec.clone());
                new_id
            });

        let new_entry = StorageAccountEntry {
            provider_id,
            auth_data,
        };
        let key = new_entry.key();
        match self
            .storage
            .accounts
            .iter_mut()
            .find(|entry| entry.key() == key)
        {
            Some(entry) => *entry = new_entry,
            None => self.storage.accounts.push(new_entry),
        }
        self.save().await?;
        Ok(key)
    }

    pub async fn delete_account(&mut self, key: &AccountKey) -> Result<(), AuthStorageError> {
        self.storage.accounts.retain(|entry| entry.key() != *key);
        let used_providers = self
            .storage
            .accounts
            .iter()
            .map(|x| x.provider_id)
            .collect::<Vec<_>>();
        self.storage
            .providers
            .retain(|id, _| used_providers.contains(id));
        self.save().await
    }

    pub fn accounts(&self) -> impl Iterator<Item = &StorageAccountEntry> {
        self.storage.accounts.iter()
    }
}
