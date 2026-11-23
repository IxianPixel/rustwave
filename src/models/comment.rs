use serde::Deserialize;

use super::{SoundCloudUser, deserialize_null_default};

/// A page of comments from `GET /tracks/{id}/comments?linked_partitioning=true`
#[derive(Deserialize, Debug, Clone)]
pub struct SoundCloudComments {
    pub collection: Vec<SoundCloudComment>,
    pub next_href: Option<String>,
}

/// A comment on a track. `timestamp` is the position in the track (ms) the
/// comment is pinned to; untimed comments have `None`.
#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct SoundCloudComment {
    pub id: u64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub body: String,
    #[serde(default)]
    pub timestamp: Option<u64>,
    pub user: SoundCloudUser,
}
