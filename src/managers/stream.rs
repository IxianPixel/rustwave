use std::sync::Arc;

use crate::managers::audio_buffer::SharedAudioBuffer;
use crate::models::{SoundCloudComment, SoundCloudTrack};
use crate::soundcloud::TokenManager;
use crate::soundcloud::{api, api_helpers};
use futures::StreamExt;
use iced::widget::image::Handle;
use tokio::sync::oneshot;

/// How many segment downloads to keep in flight at once
const SEGMENT_CONCURRENCY: usize = 8;

/// How many segments a prefetch buffers before pausing until the track is
/// actually played (~10s of audio each)
const PREFETCH_SEGMENTS: usize = 2;

/// Rough ADTS bytes per second at 160 kbps, used to pre-size the audio buffer
const BUFFER_BYTES_PER_SEC: usize = 20_000;

type StreamResult = Result<
    (
        Arc<SharedAudioBuffer>,
        Option<Handle>,
        Option<Arc<[f32]>>,
        Arc<[SoundCloudComment]>,
        TokenManager,
    ),
    (String, TokenManager),
>;

/// Resolves a track's HLS stream and starts buffering it in the background,
/// fetching artwork, waveform peaks and timed comments concurrently. Returns as
/// soon as the first audio segment is buffered, so playback can begin while
/// the rest of the track downloads.
/// Returns (audio_buffer, artwork_handle, waveform_peaks, comments, token_manager)
pub async fn download_track_stream(
    token_manager: TokenManager,
    track: &SoundCloudTrack,
) -> StreamResult {
    start_track_stream(token_manager, track, None).await
}

/// Like download_track_stream, but for the *next* queue track: the download
/// pauses after a couple of segments and resumes only when the buffer is
/// activated (i.e. the track starts playing) or stops if it is cancelled.
pub async fn prefetch_track_stream(
    token_manager: TokenManager,
    track: &SoundCloudTrack,
) -> StreamResult {
    start_track_stream(token_manager, track, Some(PREFETCH_SEGMENTS)).await
}

async fn start_track_stream(
    token_manager: TokenManager,
    track: &SoundCloudTrack,
    prefetch_window: Option<usize>,
) -> StreamResult {
    // First, get the streaming URLs from the /tracks/{id}/streams endpoint
    let (streams, mut token_manager) =
        match api_helpers::get_track_streams_with_refresh(token_manager, track.id).await {
            Ok((streams, tm)) => (streams, tm),
            Err((error, tm)) => return Err((error.to_string(), tm)),
        };

    // Get the HLS URL (prefer 160kbps, fall back to 96kbps)
    let hls_url = match streams.get_hls_url() {
        Some(url) => url.clone(),
        None => {
            return Err((
                "No HLS stream URL available for track".to_string(),
                token_manager,
            ));
        }
    };

    // Get a fresh token for the HLS download
    let access_token = match token_manager.get_fresh_token().await {
        Ok(token) => token,
        Err(error) => return Err((error.to_string(), token_manager)),
    };
    let token_secret = access_token.secret().to_string();

    // Resolve the playlist down to a concrete segment list
    let playlist = match api::resolve_hls_playlist(&token_secret, &hls_url).await {
        Ok(playlist) => playlist,
        Err(e) => {
            return Err((
                format!("Failed to resolve HLS playlist: {}", e),
                token_manager,
            ));
        }
    };
    if playlist.segment_urls.is_empty() {
        return Err((
            "HLS playlist contains no segments".to_string(),
            token_manager,
        ));
    }

    // Pre-size the buffer from the track duration to avoid reallocations
    let capacity = ((track.duration as usize / 1000) + 10) * BUFFER_BYTES_PER_SEC;
    let buffer = SharedAudioBuffer::new(
        playlist.segment_urls.len() as u32,
        capacity.min(64 * 1024 * 1024),
        prefetch_window.is_none(),
    );

    // Download and demux in the background; ready_rx fires once the first
    // segment's audio is in the buffer
    let (ready_tx, ready_rx) = oneshot::channel();
    tokio::spawn(run_hls_download(
        token_secret,
        playlist,
        Arc::clone(&buffer),
        ready_tx,
        prefetch_window,
    ));

    // Artwork and waveform download concurrently with the audio buffering
    let artwork_fut = async {
        if track.artwork_url.is_empty() {
            return None;
        }
        crate::utilities::download_image(&track.artwork_url)
            .await
            .ok()
    };
    let waveform_fut = async {
        if track.waveform_url.is_empty() {
            return None;
        }
        match crate::utilities::download_waveform_bytes(&track.waveform_url).await {
            Ok(bytes) => crate::utilities::extract_waveform_peaks(&bytes, 1800)
                .ok()
                .map(Arc::from),
            Err(_) => None,
        }
    };

    // TokenManager clones share token state, so the comments fetch can refresh
    // independently. Failure is non-fatal: the track just shows no comments.
    let comments_tm = token_manager.clone();
    let comments_fut = async move {
        match api_helpers::get_track_comments(track.id, comments_tm).await {
            Ok((comments, _)) => timed_comments(comments),
            Err((e, _)) => {
                eprintln!("Failed to load track comments: {}", e);
                Arc::from([])
            }
        }
    };

    let (ready, image_handle, waveform_peaks, comments) =
        tokio::join!(ready_rx, artwork_fut, waveform_fut, comments_fut);

    match ready {
        Ok(Ok(())) => Ok((
            buffer,
            image_handle,
            waveform_peaks,
            comments,
            token_manager,
        )),
        Ok(Err(e)) => Err((
            format!("Failed to download HLS stream: {}", e),
            token_manager,
        )),
        Err(_) => Err((
            "HLS download task stopped unexpectedly".to_string(),
            token_manager,
        )),
    }
}

/// Keeps only comments pinned to a timestamp, sorted by it, so the waveform
/// can place them and find the hovered one by binary search
fn timed_comments(mut comments: Vec<SoundCloudComment>) -> Arc<[SoundCloudComment]> {
    comments.retain(|c| c.timestamp.is_some());
    comments.sort_by_key(|c| c.timestamp);
    comments.into()
}

/// Marks the buffer finished when the download task exits by any path, so a
/// reader blocked on the audio thread can never wait forever
struct FinishGuard(Arc<SharedAudioBuffer>);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.0.finish();
    }
}

async fn run_hls_download(
    token_secret: String,
    playlist: api::HlsPlaylist,
    buffer: Arc<SharedAudioBuffer>,
    ready_tx: oneshot::Sender<Result<(), String>>,
    prefetch_window: Option<usize>,
) {
    let _guard = FinishGuard(Arc::clone(&buffer));
    let mut ready_tx = Some(ready_tx);

    let result = download_loop(
        &token_secret,
        &playlist,
        &buffer,
        &mut ready_tx,
        prefetch_window,
    )
    .await;

    if let Err(e) = &result {
        eprintln!("HLS download failed: {}", e);
    }
    if let Some(tx) = ready_tx.take() {
        let _ = tx.send(result);
    }
}

async fn download_loop(
    token_secret: &str,
    playlist: &api::HlsPlaylist,
    buffer: &SharedAudioBuffer,
    ready_tx: &mut Option<oneshot::Sender<Result<(), String>>>,
    prefetch_window: Option<usize>,
) -> Result<(), String> {
    let mut demuxer = api::HlsDemuxer::new();

    if let Some(init_url) = &playlist.init_url {
        let init = api::fetch_segment(token_secret, init_url)
            .await
            .map_err(|e| e.to_string())?;
        demuxer.push_init(&init);
    }

    // For a prefetch, only the head of the playlist is fetched up front; the
    // tail waits until the buffer is activated
    let mut urls = playlist.segment_urls.clone();
    let tail = match prefetch_window {
        Some(window) => urls.split_off(window.min(urls.len())),
        None => Vec::new(),
    };

    if fetch_and_demux(urls, token_secret, &mut demuxer, buffer, ready_tx).await? {
        return Ok(()); // cancelled
    }

    if !tail.is_empty() {
        buffer.wait_until_active().await;
        if buffer.is_cancelled() {
            return Ok(());
        }
        if fetch_and_demux(tail, token_secret, &mut demuxer, buffer, ready_tx).await? {
            return Ok(());
        }
    }

    buffer.append(&demuxer.finish());

    if buffer.available() == 0 {
        return Err("No AAC audio data found in stream".to_string());
    }
    Ok(())
}

/// Downloads the given segments (pipelined, in order), demuxing each into the
/// buffer as it arrives. Returns Ok(true) if the buffer was cancelled.
async fn fetch_and_demux(
    urls: Vec<String>,
    token_secret: &str,
    demuxer: &mut api::HlsDemuxer,
    buffer: &SharedAudioBuffer,
    ready_tx: &mut Option<oneshot::Sender<Result<(), String>>>,
) -> Result<bool, String> {
    let mut segments = futures::stream::iter(urls.into_iter().map(|url: String| {
        let token = token_secret.to_string();
        async move { api::fetch_segment(&token, &url).await }
    }))
    .buffered(SEGMENT_CONCURRENCY);

    while let Some(result) = segments.next().await {
        if buffer.is_cancelled() {
            return Ok(true);
        }
        let segment = result.map_err(|e| e.to_string())?;
        let adts = demuxer.push_segment(&segment).map_err(|e| e.to_string())?;
        buffer.append_segment(&adts);

        if buffer.available() > 0
            && let Some(tx) = ready_tx.take()
        {
            let _ = tx.send(Ok(()));
        }
    }

    Ok(false)
}
