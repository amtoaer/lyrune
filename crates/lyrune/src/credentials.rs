use anyhow::{Context as _, Result};
use lyrune_api::QqCredential;

const SERVICE: &str = "dev.lyrune";
const ACCOUNT: &str = "qqmusic";

pub struct CredentialStore;

impl CredentialStore {
    pub fn load() -> Result<Option<QqCredential>> {
        let entry =
            keyring::Entry::new(SERVICE, ACCOUNT).context(t!("credentials.connect_failed"))?;

        let serialized = match entry.get_password() {
            Ok(value) => value,
            Err(keyring::Error::NoEntry) => return Ok(None),
            Err(error) => return Err(error).context(t!("credentials.read_failed")),
        };

        serde_json::from_str(&serialized)
            .map(Some)
            .context(t!("credentials.invalid"))
    }

    pub fn save(credential: &QqCredential) -> Result<()> {
        let serialized =
            serde_json::to_string(credential).context(t!("credentials.serialize_failed"))?;
        keyring::Entry::new(SERVICE, ACCOUNT)
            .context(t!("credentials.connect_failed"))?
            .set_password(&serialized)
            .context(t!("credentials.write_failed"))
    }

    pub fn delete() -> Result<()> {
        let entry =
            keyring::Entry::new(SERVICE, ACCOUNT).context(t!("credentials.connect_failed"))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(error).context(t!("credentials.delete_failed")),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use lyrune_api::{CredentialSession, ProtocolClient, UserPlaylist};

    use super::CredentialStore;

    #[tokio::test]
    #[ignore = "requires a system keyring entry and live QQ Music network access"]
    async fn test_daily_songs() -> anyhow::Result<()> {
        use anyhow::{Context as _, ensure};
        use lyrune_api::UserPlaylistId;
        use std::sync::Arc;

        let _ = rustls::crypto::ring::default_provider().install_default();
        let stored = tokio::task::spawn_blocking(CredentialStore::load)
            .await??
            .context("no stored QQ Music credential")?;
        let credential = CredentialSession::new(stored);
        let original = credential.snapshot().unwrap();
        let playlist = UserPlaylist {
            id: UserPlaylistId::Daily,
            title: "每日 30 首".to_owned(),
            ..UserPlaylist::liked()
        };
        let result = tokio::time::timeout(
            Duration::from_secs(45),
            ProtocolClient::new()?.playlist_page(&credential, &playlist, 0, 100),
        )
        .await;
        if let Some(updated) = credential.snapshot()
            && !Arc::ptr_eq(&original, &updated)
        {
            tokio::task::spawn_blocking(move || CredentialStore::save(&updated)).await??;
        }
        let page = result??;
        ensure!(
            !page.tracks.is_empty() && !page.has_more,
            "daily songs should be a complete playlist"
        );
        eprintln!("loaded {} daily songs", page.tracks.len());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires a system keyring entry and live QQ Music network access"]
    async fn stored_credential_loads_liked_tracks() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let Some(credential) = tokio::task::spawn_blocking(CredentialStore::load)
            .await
            .expect("join keyring read")
            .expect("read system keyring")
        else {
            eprintln!("no stored QQ Music credential in this test process");
            return;
        };

        let refresh_started = Instant::now();
        let credential = CredentialSession::new(credential);
        tokio::time::timeout(Duration::from_secs(30), credential.ensure_fresh())
            .await
            .expect("credential refresh timed out")
            .expect("refresh credential");
        eprintln!("credential restored in {:?}", refresh_started.elapsed());

        let liked_started = Instant::now();
        let tracks = tokio::time::timeout(
            Duration::from_secs(30),
            ProtocolClient::new()
                .expect("create protocol client")
                .playlist_page(&credential, &UserPlaylist::liked(), 0, 1),
        )
        .await
        .expect("liked tracks request timed out")
        .expect("load liked tracks")
        .tracks;
        eprintln!(
            "loaded {} liked tracks in {:?}",
            tracks.len(),
            liked_started.elapsed()
        );

        if let Some(track) = tracks.first() {
            assert!(
                ProtocolClient::new()
                    .expect("create protocol client")
                    .track_liked(&credential, &track.mid)
                    .await
                    .expect("read liked state"),
                "the first track returned by the liked playlist is not marked as liked"
            );
            assert!(
                track.artists.trim().is_empty() || !track.artist_details.is_empty(),
                "first liked track has artists but no artist navigation metadata"
            );
            assert!(
                track.album.trim().is_empty() || !track.album_mid.trim().is_empty(),
                "first liked track has an album but no album navigation metadata"
            );
            let options = ProtocolClient::new()
                .expect("create protocol client")
                .playback_options(&credential, track)
                .await
                .expect("load playback options");
            assert!(
                !options.is_empty(),
                "first liked track has no playable quality"
            );
            eprintln!(
                "available qualities for first track: {}",
                options
                    .iter()
                    .map(|option| option.quality.label())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires a system keyring entry and live QQ Music network access"]
    async fn stored_credential_searches_each_category_and_opens_collections() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let Some(credential) = tokio::task::spawn_blocking(CredentialStore::load)
            .await
            .expect("join keyring read")
            .expect("read system keyring")
        else {
            eprintln!("no stored QQ Music credential in this test process");
            return;
        };
        let credential = CredentialSession::new(credential);
        tokio::time::timeout(Duration::from_secs(30), credential.ensure_fresh())
            .await
            .expect("credential refresh timed out")
            .expect("refresh credential");
        let client = ProtocolClient::new().expect("create protocol client");
        let results = tokio::time::timeout(
            Duration::from_secs(30),
            client.search(&credential, "周杰伦", 3),
        )
        .await
        .expect("search timed out")
        .expect("search QQ Music");

        assert!(!results.songs.items.is_empty(), "song search is empty");
        assert!(!results.artists.items.is_empty(), "artist search is empty");
        assert!(!results.albums.items.is_empty(), "album search is empty");
        assert!(
            !results.playlists.items.is_empty(),
            "playlist search is empty"
        );

        let artist = results.artists.items[0].clone();
        let artist_albums = tokio::time::timeout(
            Duration::from_secs(30),
            client.artist_albums(&credential, &artist, 0, 3),
        )
        .await
        .expect("artist albums request timed out")
        .expect("load artist albums");
        assert!(!artist_albums.items.is_empty(), "artist albums are empty");
        assert!(
            artist_albums.items.len() <= 3,
            "artist album limit was ignored"
        );

        for collection in [
            artist.into_playlist(),
            results.albums.items[0].clone().into_playlist(),
            results.playlists.items[0].clone(),
        ] {
            let page = tokio::time::timeout(
                Duration::from_secs(30),
                client.playlist_page(&credential, &collection, 0, 3),
            )
            .await
            .expect("collection request timed out")
            .expect("open search collection");
            assert!(
                !page.tracks.is_empty(),
                "{} returned no tracks",
                collection.title
            );
        }
    }
}
