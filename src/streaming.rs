//! HLS and DASH fixtures (feature `streaming-fixtures`).
//!
//! Static playlists, manifests and tiny segments with known bytes, so a test
//! can check the SHA-256 of the concatenation rather than just its length.

use crate::ServerState;
use crate::error::Error;
use crate::handler::{Writer, serve_bytes, serve_status};
use crate::request::Request;

const M3U8: &str = "application/vnd.apple.mpegurl";
const TS: &str = "video/mp2t";

const HLS_VOD_MASTER: &str = "\
#EXTM3U\n\
#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360\n\
media360.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720\n\
media.m3u8\n";

const HLS_VOD_MEDIA360: &str = "\
#EXTM3U\n\
#EXT-X-VERSION:3\n\
#EXT-X-TARGETDURATION:4\n\
#EXT-X-MEDIA-SEQUENCE:1\n\
#EXTINF:4.0,\n\
seg360.ts\n\
#EXT-X-ENDLIST\n";

const HLS_SEG360: &[u8] = b"LOW-QUALITY-PAYLOAD-360P-AAAA";

const HLS_VOD_MEDIA: &str = "\
#EXTM3U\n\
#EXT-X-VERSION:3\n\
#EXT-X-TARGETDURATION:4\n\
#EXT-X-MEDIA-SEQUENCE:1\n\
#EXTINF:4.0,\n\
seg0.ts\n\
#EXTINF:4.0,\n\
seg1.ts\n\
#EXT-X-ENDLIST\n";

/// Segment 0 of every fixture.
pub const SEGMENT_0: &[u8] = b"SEG0-PAYLOAD-AAAAAAAAAAAAAAAA";
/// Segment 1 of every fixture.
pub const SEGMENT_1: &[u8] = b"SEG1-PAYLOAD-BBBBBBBBBBBBBBBB";

const HLS_RANGE_MEDIA: &str = "\
#EXTM3U\n\
#EXT-X-VERSION:4\n\
#EXT-X-TARGETDURATION:4\n\
#EXT-X-MEDIA-SEQUENCE:1\n\
#EXTINF:4.0,\n\
#EXT-X-BYTERANGE:29@0\n\
blob.ts\n\
#EXTINF:4.0,\n\
#EXT-X-BYTERANGE:29@29\n\
blob.ts\n\
#EXT-X-ENDLIST\n";

const HLS_RANGE_BLOB: &[u8] = b"SEG0-PAYLOAD-AAAAAAAAAAAAAAAASEG1-PAYLOAD-BBBBBBBBBBBBBBBB";

/// AES-128 key served at `/hls/aes/key.bin`.
pub const HLS_AES_KEY: &[u8; 16] = b"0123456789abcdef";

const HLS_AES_MEDIA: &str = "\
#EXTM3U\n\
#EXT-X-VERSION:3\n\
#EXT-X-TARGETDURATION:4\n\
#EXT-X-MEDIA-SEQUENCE:1\n\
#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n\
#EXTINF:4.0,\n\
seg0.ts\n\
#EXTINF:4.0,\n\
seg1.ts\n\
#EXT-X-ENDLIST\n";

/// Master with separate AUDIO and SUBTITLES renditions; video is the VOD
/// media playlist.
const HLS_MEDIA_MASTER: &str = "\
#EXTM3U\n\
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"uk\",LANGUAGE=\"uk\",DEFAULT=YES,URI=\"audio.m3u8\"\n\
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"uk\",LANGUAGE=\"uk\",URI=\"subs.vtt\"\n\
#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720,AUDIO=\"aac\",SUBTITLES=\"subs\"\n\
media.m3u8\n";

const HLS_MEDIA_AUDIO: &str = "\
#EXTM3U\n\
#EXT-X-VERSION:3\n\
#EXT-X-TARGETDURATION:4\n\
#EXT-X-MEDIA-SEQUENCE:1\n\
#EXTINF:4.0,\n\
audio.ts\n\
#EXT-X-ENDLIST\n";

const HLS_AUDIO_SEG: &[u8] = b"AUDIO-TRACK-PAYLOAD";

const HLS_MEDIA_SUBS: &str = "\
WEBVTT\n\
\n\
00:00:00.000 --> 00:00:04.000\n\
українські субтитри\n";

/// FairPlay SAMPLE-AES: the URI is `skd://`, no key file is served.
const HLS_DRM_MEDIA: &str = "\
#EXTM3U\n\
#EXT-X-VERSION:3\n\
#EXT-X-TARGETDURATION:4\n\
#EXT-X-MEDIA-SEQUENCE:1\n\
#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://fairplay\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n\
#EXTINF:4.0,\n\
seg0.ts\n\
#EXT-X-ENDLIST\n";

const DASH_VOD_MPD: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT8S" minBufferTime="PT1S" profiles="urn:mpeg:dash:profile:isoff-on-demand:2011">
  <Period duration="PT8S">
    <AdaptationSet mimeType="video/mp4" contentType="video">
      <Representation id="360" bandwidth="800000" width="640" height="360">
        <SegmentList timescale="1" duration="4">
          <Initialization sourceURL="seg-init"/>
          <SegmentURL media="seg-0"/>
          <SegmentURL media="seg-1"/>
        </SegmentList>
      </Representation>
      <Representation id="720" bandwidth="2000000" width="1280" height="720">
        <SegmentList timescale="1" duration="4">
          <Initialization sourceURL="seg-init"/>
          <SegmentURL media="seg-0"/>
          <SegmentURL media="seg-1"/>
        </SegmentList>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>
"#;

const DASH_DRM_MPD: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" xmlns:cenc="urn:mpeg:cenc:2013" type="static" mediaPresentationDuration="PT4S" minBufferTime="PT1S" profiles="urn:mpeg:dash:profile:isoff-on-demand:2011">
  <Period>
    <AdaptationSet mimeType="video/mp4" contentType="video">
      <ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed" value="Widevine"/>
      <Representation id="1" bandwidth="1000000" height="720">
        <SegmentList timescale="1" duration="4">
          <Initialization sourceURL="seg-init"/>
          <SegmentURL media="seg-0"/>
        </SegmentList>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>
"#;

const DASH_LIVE_MPD: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="dynamic" minimumUpdatePeriod="PT5S" minBufferTime="PT1S" profiles="urn:mpeg:dash:profile:isoff-live:2011">
  <Period>
    <AdaptationSet mimeType="video/mp4" contentType="video">
      <Representation id="1" bandwidth="1000000" height="720">
        <SegmentTemplate media="live-$Number$.m4s" timescale="1" duration="2" startNumber="1"/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>
"#;

const DASH_INIT: &[u8] = b"INIT-PAYLOAD-DASH-AAAAAAAAAA";

/// Last path segment, without the query: the fixture file name.
fn file_name(req: &Request) -> &str {
    let path = req.target.split('?').next().unwrap_or(req.target.as_str());
    path.rsplit('/').next().unwrap_or("")
}

/// Dispatch for `/hls/*` and `/dash/*`.
pub(crate) async fn route(
    wr: &mut Writer,
    req: &Request,
    segs: &[&str],
    state: &ServerState,
) -> Result<(), Error> {
    let name = file_name(req);
    let body: Option<(&str, Vec<u8>)> = match (segs, name) {
        (["hls", "vod"], "master.m3u8") => Some((M3U8, HLS_VOD_MASTER.into())),
        (["hls", "vod"], "media.m3u8") => Some((M3U8, HLS_VOD_MEDIA.into())),
        (["hls", "vod"], "media360.m3u8") => Some((M3U8, HLS_VOD_MEDIA360.into())),
        (["hls", "vod"], "seg360.ts") => Some((TS, HLS_SEG360.into())),

        (["hls", "live"], "media.m3u8") => Some((M3U8, live_media_body(state.live_tick()).into())),

        (["hls", "range"], "media.m3u8") => Some((M3U8, HLS_RANGE_MEDIA.into())),
        (["hls", "range"], "blob.ts") => Some((TS, HLS_RANGE_BLOB.into())),

        (["hls", "aes"], "media.m3u8") => Some((M3U8, HLS_AES_MEDIA.into())),
        (["hls", "aes"], "key.bin") => Some(("application/octet-stream", HLS_AES_KEY.into())),
        (["hls", "aes"], "seg0.ts") => Some((TS, aes128_cbc_encrypt(SEGMENT_0, 1)?)),
        (["hls", "aes"], "seg1.ts") => Some((TS, aes128_cbc_encrypt(SEGMENT_1, 2)?)),

        (["hls", "media"], "master.m3u8") => Some((M3U8, HLS_MEDIA_MASTER.into())),
        (["hls", "media"], "media.m3u8") => Some((M3U8, HLS_VOD_MEDIA.into())),
        (["hls", "media"], "audio.m3u8") => Some((M3U8, HLS_MEDIA_AUDIO.into())),
        (["hls", "media"], "subs.vtt") => Some(("text/vtt", HLS_MEDIA_SUBS.into())),
        (["hls", "media"], "audio.ts") => Some((TS, HLS_AUDIO_SEG.into())),

        (["hls", "drm"], "media.m3u8") => Some((M3U8, HLS_DRM_MEDIA.into())),

        (["hls", "vod" | "live" | "media" | "drm"], "seg0.ts") => Some((TS, SEGMENT_0.into())),
        (["hls", "vod" | "live" | "media"], "seg1.ts") => Some((TS, SEGMENT_1.into())),

        // `seg-init` / `seg-0` have no dot, so `path_segments` keeps them.
        (["dash", "vod"] | ["dash", "vod", _], "manifest.mpd") => {
            Some(("application/dash+xml", DASH_VOD_MPD.into()))
        }
        (["dash", "vod"] | ["dash", "vod", _], "drm.mpd") => {
            Some(("application/dash+xml", DASH_DRM_MPD.into()))
        }
        (["dash", "vod"] | ["dash", "vod", _], "live.mpd") => {
            Some(("application/dash+xml", DASH_LIVE_MPD.into()))
        }
        (["dash", "vod", _], "seg-init") => Some(("video/mp4", DASH_INIT.into())),
        (["dash", "vod", _], "seg-0") => Some(("video/mp4", SEGMENT_0.into())),
        (["dash", "vod", _], "seg-1") => Some(("video/mp4", SEGMENT_1.into())),
        _ => None,
    };

    match body {
        Some((content_type, bytes)) => serve_bytes(wr, req, content_type, &bytes).await,
        None => {
            let msg = format!(
                "unknown streaming fixture {:?} (segments {segs:?}, file {name:?})",
                req.target
            );
            serve_status(wr, 404, &[], msg.as_bytes()).await
        }
    }
}

/// Live playlist with a sliding window: a client that only downloads the
/// "current" playlist once it sees ENDLIST loses seg0. It must fetch segments
/// as soon as they appear.
fn live_media_body(tick: u8) -> &'static str {
    match tick {
        1 => {
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:100\n\
             #EXTINF:1.0,\nseg0.ts\n"
        }
        2 => {
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:101\n\
             #EXTINF:1.0,\nseg1.ts\n"
        }
        _ => {
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:101\n\
             #EXTINF:1.0,\nseg1.ts\n#EXT-X-ENDLIST\n"
        }
    }
}

/// AES-128-CBC with PKCS#7 padding and the HLS default IV (the media
/// sequence number, big-endian, in the last 8 bytes).
fn aes128_cbc_encrypt(plain: &[u8], sequence: u64) -> Result<Vec<u8>, Error> {
    use aes::Aes128;
    use cbc::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
    type Enc = cbc::Encryptor<Aes128>;

    let mut iv = [0u8; 16];
    iv[8..].copy_from_slice(&sequence.to_be_bytes());
    let enc = Enc::new(HLS_AES_KEY.into(), &iv.into());
    let mut buf = vec![0u8; plain.len() + 16];
    buf[..plain.len()].copy_from_slice(plain);
    let out = enc
        .encrypt_padded_mut::<Pkcs7>(&mut buf, plain.len())
        .map_err(|_| Error::InvalidScenario("AES padding buffer too small".into()))?;
    Ok(out.to_vec())
}
