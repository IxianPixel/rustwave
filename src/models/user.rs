use serde::{Deserialize, Serialize};

use crate::models::{SoundCloudPlaylist, SoundCloudTrack};

use super::deserialize_null_default;

#[derive(Deserialize, Debug, Clone)]
pub struct SoundCloudUsers {
    pub collection: Vec<SoundCloudUser>,
}

#[derive(Deserialize, Serialize, Clone, PartialEq, Eq, Debug, Default)]
pub struct SoundCloudUser {
    #[serde(default)]
    pub urn: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub username: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub full_name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub avatar_url: String,
    pub followers_count: Option<u64>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct SoundCloudUserProfile {
    pub user: SoundCloudUser,
    pub tracks: Vec<SoundCloudTrack>,
    pub tracks_next_href: Option<String>,
    pub playlists: Vec<SoundCloudPlaylist>,
    pub playlists_next_href: Option<String>,
}
