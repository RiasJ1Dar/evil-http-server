//! Self-tests of the HLS/DASH fixtures (feature `streaming-fixtures`).

#![cfg(feature = "streaming-fixtures")]

mod common;

use anyhow::Result;
use common::get;
use evil_http_server::EvilServer;
use evil_http_server::streaming::{SEGMENT_0, SEGMENT_1};

#[tokio::test]
async fn hls_vod_master_media_and_segments() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let master = get(a, "/hls/vod/master.m3u8").await?;
    assert_eq!(master.status, 200);
    assert_eq!(
        master.require("content-type")?,
        "application/vnd.apple.mpegurl"
    );
    assert!(master.text().contains("media360.m3u8"));

    let media = get(a, "/hls/vod/media.m3u8").await?;
    assert!(media.text().contains("#EXT-X-ENDLIST"));
    assert_eq!(get(a, "/hls/vod/seg0.ts").await?.body, SEGMENT_0);
    assert_eq!(get(a, "/hls/vod/seg1.ts").await?.body, SEGMENT_1);

    s.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn hls_live_window_slides_by_request_count() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let t1 = get(a, "/hls/live/media.m3u8").await?.text();
    let t2 = get(a, "/hls/live/media.m3u8").await?.text();
    let t3 = get(a, "/hls/live/media.m3u8").await?.text();
    let t4 = get(a, "/hls/live/media.m3u8").await?.text();
    assert!(t1.contains("seg0.ts") && t2.contains("seg0.ts"));
    assert!(!t1.contains("ENDLIST"));
    assert!(
        t3.contains("seg1.ts") && !t3.contains("seg0.ts"),
        "seg0 fell out: {t3}"
    );
    assert!(t4.contains("#EXT-X-ENDLIST"), "{t4}");

    s.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn hls_aes_segments_are_encrypted() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let media = get(a, "/hls/aes/media.m3u8").await?.text();
    assert!(media.contains("METHOD=AES-128"), "{media}");
    let key = get(a, "/hls/aes/key.bin").await?;
    assert_eq!(key.body, evil_http_server::streaming::HLS_AES_KEY);

    let seg = get(a, "/hls/aes/seg0.ts").await?;
    assert_eq!(seg.status, 200);
    assert_eq!(seg.body.len(), 32, "29 bytes + PKCS#7 padding = 2 blocks");
    assert_ne!(
        &seg.body[..SEGMENT_0.len()],
        SEGMENT_0,
        "must not be plain text"
    );

    s.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn hls_byte_range_blob_is_both_segments() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let media = get(a, "/hls/range/media.m3u8").await?.text();
    assert!(media.contains("#EXT-X-BYTERANGE:29@29"), "{media}");
    let blob = get(a, "/hls/range/blob.ts").await?.body;
    assert_eq!(blob, [SEGMENT_0, SEGMENT_1].concat());

    s.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn hls_media_master_has_audio_and_subtitles() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let master = get(a, "/hls/media/master.m3u8").await?;
    assert_eq!(master.status, 200);
    let text = master.text();
    assert!(
        text.contains("#EXT-X-MEDIA:TYPE=AUDIO") && text.contains("audio.m3u8"),
        "master must declare AUDIO: {text}"
    );
    assert!(
        text.contains("#EXT-X-MEDIA:TYPE=SUBTITLES") && text.contains("subs.vtt"),
        "master must declare SUBTITLES: {text}"
    );

    let audio = get(a, "/hls/media/audio.m3u8").await?;
    assert_eq!(audio.status, 200);
    assert!(audio.text().contains("audio.ts"));
    let audio_seg = get(a, "/hls/media/audio.ts").await?;
    assert_eq!(audio_seg.body, b"AUDIO-TRACK-PAYLOAD");

    let subs = get(a, "/hls/media/subs.vtt").await?;
    assert_eq!(subs.status, 200);
    assert!(subs.text().contains("WEBVTT"), "subtitles must be WebVTT");

    let unknown = get(a, "/hls/media/nope.bin").await?;
    assert_eq!(unknown.status, 404);
    assert!(
        unknown.text().contains("unknown streaming fixture"),
        "{}",
        unknown.text()
    );

    s.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn hls_drm_has_keyformat_and_sample_aes() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let r = get(a, "/hls/drm/media.m3u8").await?;
    assert_eq!(r.status, 200);
    let text = r.text();
    assert!(
        text.contains("SAMPLE-AES") && text.contains("KEYFORMAT"),
        "{text}"
    );
    assert!(text.contains("com.apple.streamingkeydelivery"), "{text}");
    assert!(text.contains("skd://fairplay"), "the key is skd://: {text}");

    let key = get(a, "/hls/drm/key.bin").await?;
    assert_eq!(key.status, 404, "no key file is served");

    s.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn dash_vod_serves_manifest_and_segments() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let mpd = get(a, "/dash/vod/manifest.mpd").await?;
    assert_eq!(mpd.status, 200);
    let text = mpd.text();
    assert!(
        text.contains("MPD") && text.contains("seg-init") && text.contains("seg-0"),
        "{text}"
    );

    let init = get(a, "/dash/vod/seg-init").await?;
    assert_eq!(init.status, 200);
    assert_eq!(&init.body, b"INIT-PAYLOAD-DASH-AAAAAAAAAA");
    assert_eq!(get(a, "/dash/vod/seg-0").await?.body, SEGMENT_0);

    let drm = get(a, "/dash/vod/drm.mpd").await?;
    assert!(drm.text().contains("Widevine"));

    let live = get(a, "/dash/vod/live.mpd").await?;
    assert!(
        live.text().contains("dynamic"),
        "live MPD must be type=dynamic"
    );

    s.shutdown().await;
    Ok(())
}
