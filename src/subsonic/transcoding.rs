//! `getTranscodeDecision`: whether an app can play a song as it is, or what to convert it to.
//! [Extension](https://opensubsonic.github.io/docs/extensions/transcoding/)

use std::path::Path;

use serde::Deserialize;

use crate::AppState;
use crate::db::viewer::Viewer;
use crate::library::tags::{self, Format};
use crate::transcode::{Codec, Properties, Target};

use super::error::ApiError;
use super::params::Params;
use super::response::{Element, envelope};
use super::streaming;

/// What an app can play. Unknown fields are ignored, and all known ones may be missing.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ClientInfo {
    /// Bitrates are in bit/s here. Zero means no limit.
    max_audio_bitrate: i64,
    max_transcoding_audio_bitrate: i64,
    direct_play_profiles: Vec<DirectPlayProfile>,
    transcoding_profiles: Vec<TranscodingProfile>,
    codec_profiles: Vec<CodecProfile>,
}

/// Empty lists allow everything.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct DirectPlayProfile {
    containers: Vec<String>,
    audio_codecs: Vec<String>,
    protocols: Vec<String>,
    max_audio_channels: i64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct TranscodingProfile {
    container: String,
    audio_codec: String,
    protocol: String,
    max_audio_channels: i64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CodecProfile {
    name: String,
    limitations: Vec<Limitation>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Limitation {
    name: String,
    comparison: String,
    values: Vec<String>,
    required: bool,
}

struct Decision {
    /// Why each direct play profile does not fit. `None` if one does.
    obstacles: Option<Vec<String>>,
    /// The conversion, and the app's own name for its container.
    target: Option<(Target, String)>,
}

pub async fn get_transcode_decision(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
    body: &[u8],
) -> Result<Element, ApiError> {
    if body.is_empty() {
        return Err(ApiError::new(
            10,
            "Send a POST request with the app's capabilities as JSON in the body.",
        ));
    }
    let client: ClientInfo = serde_json::from_slice(body)
        .map_err(|error| ApiError::generic(format!("The capabilities are not valid: {error}")))?;
    let track = streaming::media(state, viewer, params).await?;
    let path = Path::new(&track.folder).join(&track.path);
    streaming::check_readable(&path).await?;
    let format = {
        let path = path.clone();
        tokio::task::spawn_blocking(move || tags::format(&path)).await
    };
    let format = match format {
        Ok(Ok(format)) => format,
        Ok(Err(error)) => {
            tracing::warn!("cannot read {}: {error}", path.display());
            return Err(ApiError::generic("The server cannot read the song."));
        }
        Err(_) => return Err(ApiError::generic("The server cannot read the song.")),
    };
    let source = streaming::properties(&track);
    let decision = decide(&client, format, source);

    let bits = |kilobits: i64| kilobits * 1000;
    let source_stream = Element::new()
        .attribute("protocol", "http")
        .attribute("container", format.container)
        .attribute("codec", format.codec)
        .optional("audioChannels", source.channels)
        .optional("audioBitrate", source.bitrate.map(bits))
        .optional("audioSamplerate", source.sample_rate)
        .optional("audioBitdepth", source.bit_depth);
    let can_play = decision.obstacles.is_none();
    let mut element = Element::new()
        .attribute("canDirectPlay", can_play)
        .attribute("canTranscode", decision.target.is_some());
    if !can_play && decision.target.is_none() {
        element = element.attribute(
            "errorReason",
            "The app can neither play this song as it is nor any format the server converts to \
             (MP3 and Opus over http).",
        );
    }
    if let Some(obstacles) = decision.obstacles {
        let reasons = obstacles.into_iter().map(Into::into).collect();
        element = element.values("transcodeReason", reasons);
    }
    element = element.child("sourceStream", source_stream);
    if let Some((target, container)) = decision.target {
        element = element
            .attribute("transcodeParams", target.to_string())
            .child(
                "transcodeStream",
                Element::new()
                    .attribute("protocol", "http")
                    .attribute("container", container)
                    .attribute("codec", target.codec.name())
                    .attribute("audioChannels", target.channels)
                    .attribute("audioBitrate", bits(target.bitrate))
                    .attribute("audioSamplerate", target.sample_rate),
            );
    }
    Ok(envelope(true).child("transcodeDecision", element))
}

fn decide(client: &ClientInfo, format: Format, source: Properties) -> Decision {
    let obstacles: Vec<_> = client
        .direct_play_profiles
        .iter()
        .map(|profile| obstacle(client, profile, format, source))
        .collect();
    if obstacles.iter().any(Option::is_none) {
        return Decision {
            obstacles: None,
            target: None,
        };
    }
    Decision {
        obstacles: Some(obstacles.into_iter().flatten().collect()),
        // The app lists its favourite first.
        target: client
            .transcoding_profiles
            .iter()
            .find_map(|profile| conversion(client, profile, source)),
    }
}

/// Why the app cannot play the song with this profile, if so.
fn obstacle(
    client: &ClientInfo,
    profile: &DirectPlayProfile,
    format: Format,
    source: Properties,
) -> Option<String> {
    let allows = |list: &[String], normal: fn(&str) -> String, name: &str| {
        list.is_empty() || list.iter().any(|item| normal(item) == normal(name))
    };
    if !allows(&profile.protocols, str::to_lowercase, "http") {
        return Some("ProtocolNotSupported".to_owned());
    }
    if !allows(&profile.containers, container, format.container) {
        return Some("ContainerNotSupported".to_owned());
    }
    if !allows(&profile.audio_codecs, codec, format.codec) {
        return Some("AudioCodecNotSupported".to_owned());
    }
    if above(source.channels, profile.max_audio_channels) {
        return Some("AudioChannelsNotSupported".to_owned());
    }
    if above(source.bitrate, client.max_audio_bitrate / 1000) {
        return Some("AudioBitrateNotSupported".to_owned());
    }
    limitations(client, format.codec)
        .filter(|limitation| limitation.required)
        .find(|limitation| !limitation.allows_source(source))
        .map(|limitation| format!("{} is not supported", limitation.name))
}

/// Whether a known value is above a limit. Zero means no limit.
fn above(value: Option<i64>, limit: i64) -> bool {
    limit > 0 && value.is_some_and(|value| value > limit)
}

/// The best conversion that fits the profile.
fn conversion(
    client: &ClientInfo,
    profile: &TranscodingProfile,
    source: Properties,
) -> Option<(Target, String)> {
    if !(profile.protocol.is_empty() || profile.protocol.eq_ignore_ascii_case("http")) {
        return None;
    }
    let target_codec = [Codec::Mp3, Codec::Opus]
        .into_iter()
        .find(|known| known.name() == codec(&profile.audio_codec))?;
    if !profile.container.is_empty() && container(&profile.container) != target_codec.container() {
        return None;
    }
    let limit = [
        client.max_audio_bitrate,
        client.max_transcoding_audio_bitrate,
    ]
    .into_iter()
    .filter(|&limit| limit > 0)
    .min()
    .map(|limit| limit / 1000);
    let fits = |target: &Target, all: bool| {
        !above(Some(target.channels), profile.max_audio_channels)
            && limitations(client, target_codec.name())
                .filter(|limitation| all || limitation.required)
                .all(|limitation| limitation.allows_target(target))
    };
    // Optional limitations are followed if that is possible.
    let target = Target::choose(target_codec, source, limit, |target| fits(target, true))
        .or_else(|| Target::choose(target_codec, source, limit, |target| fits(target, false)))?;
    let name = if profile.container.is_empty() {
        target_codec.container().to_owned()
    } else {
        profile.container.clone()
    };
    Some((target, name))
}

fn limitations<'a>(client: &'a ClientInfo, name: &str) -> impl Iterator<Item = &'a Limitation> {
    let name = codec(name);
    client
        .codec_profiles
        .iter()
        .filter(move |profile| codec(&profile.name) == name)
        .flat_map(|profile| &profile.limitations)
}

impl Limitation {
    /// A value that the server does not know does not pass.
    fn allows_source(&self, source: Properties) -> bool {
        let value = match self.name.as_str() {
            "audioChannels" => source.channels,
            "audioBitrate" => source.bitrate.map(|bitrate| bitrate * 1000),
            "audioSamplerate" => source.sample_rate,
            "audioBitdepth" => source.bit_depth,
            _ => None,
        };
        value.is_some_and(|value| self.allows(value))
    }

    /// MP3 and Opus have neither a bit depth nor profiles.
    fn allows_target(&self, target: &Target) -> bool {
        match self.name.as_str() {
            "audioChannels" => self.allows(target.channels),
            "audioBitrate" => self.allows(target.bitrate * 1000),
            "audioSamplerate" => self.allows(target.sample_rate),
            _ => true,
        }
    }

    fn allows(&self, value: i64) -> bool {
        let mut values = self.values.iter().map(|text| text.trim().parse::<i64>());
        match self.comparison.as_str() {
            "Equals" => values.any(|allowed| allowed == Ok(value)),
            "NotEquals" => values.all(|refused| refused != Ok(value)),
            "LessThanEqual" => matches!(values.next(), Some(Ok(limit)) if value <= limit),
            "GreaterThanEqual" => matches!(values.next(), Some(Ok(limit)) if value >= limit),
            _ => false,
        }
    }
}

/// One name for each container, because apps use several.
fn container(name: &str) -> String {
    let name = name.to_lowercase();
    match name.as_str() {
        "m4a" | "m4b" | "mov" => "mp4",
        "oga" | "opus" => "ogg",
        "mpeg" | "mpga" => "mp3",
        "aif" => "aiff",
        "wave" => "wav",
        "adts" => "aac",
        "wavpack" => "wv",
        "musepack" => "mpc",
        _ => return name,
    }
    .to_owned()
}

fn codec(name: &str) -> String {
    let name = name.to_lowercase();
    match name.as_str() {
        "wav" | "aiff" => "pcm",
        "wavpack" => "wv",
        "musepack" => "mpc",
        _ if name.starts_with("pcm_") => "pcm",
        _ => return name,
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const FLAC: Format = Format {
        container: "flac",
        codec: "flac",
    };
    const HIGH: Properties = Properties {
        bitrate: Some(3000),
        sample_rate: Some(96_000),
        bit_depth: Some(24),
        channels: Some(6),
    };

    /// The reasons against direct play, and the conversion.
    fn decided(client: Value, format: Format, source: Properties) -> (Vec<String>, String) {
        let client = serde_json::from_value(client).unwrap();
        let decision = decide(&client, format, source);
        (
            decision
                .obstacles
                .unwrap_or_else(|| vec!["plays".to_owned()]),
            decision.target.map_or_else(
                || "none".to_owned(),
                |(target, name)| format!("{target} in {name}"),
            ),
        )
    }

    fn flac(more: Value) -> Value {
        let mut client = json!({"directPlayProfiles":
            [{"containers": ["FLAC"], "audioCodecs": ["flac"], "protocols": ["http"]}]});
        for (name, value) in more.as_object().unwrap() {
            client[name] = value.clone();
        }
        client
    }

    fn limited(name: &str, comparison: &str, values: &[&str], required: bool) -> Value {
        flac(
            json!({"codecProfiles": [{"type": "AudioCodec", "name": "flac", "limitations":
            [{"name": name, "comparison": comparison, "values": values, "required": required}]}]}),
        )
    }

    #[test]
    fn direct_play_needs_one_fitting_profile() {
        let plays = |client| decided(client, FLAC, HIGH).0 == ["plays"];
        assert!(plays(flac(json!({}))));
        assert!(plays(json!({"directPlayProfiles": [{}]})));
        assert!(plays(flac(
            json!({"maxAudioBitrate": 3_000_000, "future": 1})
        )));
        assert!(!plays(flac(json!({"maxAudioBitrate": 2_999_000}))));
        assert!(!plays(json!({})));

        let profiles = json!({"directPlayProfiles": [
            {"protocols": ["hls"]},
            {"containers": ["mp3"]},
            {"containers": ["flac"], "audioCodecs": ["alac"]},
            {"maxAudioChannels": 2},
        ]});
        assert_eq!(
            decided(profiles, FLAC, HIGH).0,
            [
                "ProtocolNotSupported",
                "ContainerNotSupported",
                "AudioCodecNotSupported",
                "AudioChannelsNotSupported"
            ]
        );
        let m4a = Format {
            container: "mp4",
            codec: "aac",
        };
        let app = json!({"directPlayProfiles": [{"containers": ["m4a"], "audioCodecs": ["AAC"]}]});
        assert_eq!(decided(app, m4a, HIGH).0, ["plays"]);
    }

    #[test]
    fn required_limitations_decide_about_direct_play() {
        for (name, comparison, values, fits) in [
            (
                "audioSamplerate",
                "LessThanEqual",
                &["96000", "1"][..],
                true,
            ),
            ("audioSamplerate", "LessThanEqual", &["48000"], false),
            ("audioBitdepth", "GreaterThanEqual", &["24"], true),
            ("audioBitdepth", "GreaterThanEqual", &["32"], false),
            ("audioChannels", "Equals", &["1", "6"], true),
            ("audioChannels", "Equals", &["1", "2"], false),
            ("audioBitrate", "NotEquals", &["1", "2"], true),
            ("audioBitrate", "NotEquals", &["1", "3000000"], false),
            ("audioProfile", "Equals", &["LC"], false),
            ("audioChannels", "Unknown", &["6"], false),
            ("audioChannels", "LessThanEqual", &[], false),
        ] {
            let plays = |required| {
                let client = limited(name, comparison, values, required);
                decided(client, FLAC, HIGH).0 == ["plays"]
            };
            assert_eq!(plays(true), fits, "{name} {comparison} {values:?}");
            assert!(plays(false));
        }
    }

    #[test]
    fn conversions_follow_the_first_possible_profile() {
        let convert = |more: Value, profiles: Value| {
            let mut client = more;
            client["transcodingProfiles"] = profiles;
            decided(client, FLAC, HIGH).1
        };
        let mp3 = json!([{"container": "mp3", "audioCodec": "mp3", "protocol": "http"}]);
        assert_eq!(convert(json!({}), mp3.clone()), "mp3-320-48000-2 in mp3");
        assert_eq!(convert(flac(json!({})), mp3.clone()), "none");
        assert_eq!(
            convert(json!({"maxTranscodingAudioBitrate": 130_000}), mp3.clone()),
            "mp3-128-48000-2 in mp3"
        );
        assert_eq!(
            convert(
                json!({"maxAudioBitrate": 96_000, "maxTranscodingAudioBitrate": 256_000}),
                mp3.clone()
            ),
            "mp3-96-48000-2 in mp3"
        );
        let several = json!([
            {"container": "mp3", "audioCodec": "mp3", "protocol": "hls"},
            {"container": "flac", "audioCodec": "flac", "protocol": "http"},
            {"container": "webm", "audioCodec": "opus", "protocol": "http"},
            {"container": "opus", "audioCodec": "opus", "protocol": "http", "maxAudioChannels": 1},
            {"container": "mp3", "audioCodec": "mp3", "protocol": "http"},
        ]);
        assert_eq!(convert(json!({}), several), "opus-160-48000-1 in opus");
        assert_eq!(
            convert(
                json!({}),
                json!([{"container": "mp4", "audioCodec": "aac"}])
            ),
            "none"
        );

        let limits = |required, rate: &str| {
            json!({"codecProfiles": [{"name": "mp3", "limitations": [
                {"name": "audioBitrate", "comparison": "LessThanEqual", "values": ["200000"],
                 "required": true},
                {"name": "audioSamplerate", "comparison": "Equals", "values": [rate],
                 "required": required},
                {"name": "audioBitdepth", "comparison": "Equals", "values": ["16"],
                 "required": true}]}]})
        };
        assert_eq!(
            convert(limits(false, "44100"), mp3.clone()),
            "mp3-192-44100-2 in mp3"
        );
        assert_eq!(
            convert(limits(false, "8000"), mp3.clone()),
            "mp3-192-48000-2 in mp3"
        );
        assert_eq!(convert(limits(true, "8000"), mp3), "none");
    }
}
