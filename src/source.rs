use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Default, Deserialize, Serialize)]
pub struct Index {
    pub format_version: u32,
    pub builds: BTreeMap<String, Record>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Record {
    pub archive: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub revision: u32,
    #[serde(default)]
    pub nickname: Option<String>,
    pub fingerprint: String,
    pub files: BTreeMap<String, String>,
}

impl Record {
    pub fn new(archive: String, files: BTreeMap<String, String>) -> Result<Self> {
        let fingerprint = hex::encode(Sha256::digest(serde_json::to_vec(&files)?));
        Ok(Self {
            archive,
            url: String::new(),
            bytes: 0,
            sha256: None,
            revision: 0,
            nickname: None,
            fingerprint,
            files,
        })
    }
}
