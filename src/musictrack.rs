use anyhow::Result;
use std::sync::Arc;
use symphonia::core::{
    codecs::audio::{AudioDecoder, AudioDecoderOptions},
    formats::probe::Hint,
    formats::{FormatReader, TrackType},
    io::MediaSourceStream,
    meta::{StandardTag, StandardVisualKey},
    units::{Time, Timestamp},
};

use crate::audio::{BitsPerSample, SampleRate};

pub struct MusicTrack {
    pub path: String,
    pub sample: SampleRate,
    pub channels: usize,
    pub bits_per_sample: BitsPerSample,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: Time,
    pub probed: bool,
    pub cover_art: Option<Arc<[u8]>>,
    pub cover_art_mime: Option<String>,
}

impl MusicTrack {
    /// Create an unprobed entry using only the filename — no I/O.
    pub fn from_path(path: String) -> Self {
        let title = std::path::Path::new(&path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Unknown")
            .to_string();
        Self {
            path,
            sample: SampleRate(0),
            channels: 0,
            bits_per_sample: BitsPerSample(0),
            title,
            artist: String::new(),
            album: String::new(),
            duration: Time::default(),
            probed: false,
            cover_art: None,
            cover_art_mime: None,
        }
    }

    /// Scan metadata only — does not create a decoder or retain the file handle.
    /// Used by the background prober for playlist display.
    pub fn new(path: String) -> Result<Self> {
        let source = std::fs::File::open(&path)?;
        let mss = MediaSourceStream::new(Box::new(source), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = std::path::Path::new(&path).extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let mut format = symphonia::default::get_probe()
            .probe(&hint, mss, Default::default(), Default::default())?;

        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| anyhow::anyhow!("No audio track found in {}", path))?;
        let audio = track
            .codec_params
            .as_ref()
            .and_then(|c| c.audio())
            .ok_or_else(|| anyhow::anyhow!("No audio codec parameters in {}", path))?;
        let samplerate = audio.sample_rate.unwrap_or(44100);
        let channels = audio.channels.as_ref().map(|c| c.count()).unwrap_or(2);
        let bits_per_sample = audio.bits_per_sample.unwrap_or(16) as u16;
        let duration = track
            .time_base
            .unwrap_or_default()
            .calc_time_saturating(Timestamp::new(track.num_frames.unwrap_or(0) as i64));

        let metadata = format.metadata().skip_to_latest().cloned();

        let artist = find_std_tag(&metadata, TagField::Artist)
            .unwrap_or_else(|| "Unknown Artist".to_string());
        let title = find_std_tag(&metadata, TagField::Title)
            .unwrap_or_else(|| "Unknown Title".to_string());
        let album = find_std_tag(&metadata, TagField::Album)
            .unwrap_or_else(|| "Unknown Album".to_string());

        let (cover_art, cover_art_mime) = find_cover_art(&metadata);

        Ok(Self {
            path,
            sample: SampleRate(samplerate),
            channels,
            bits_per_sample: BitsPerSample(bits_per_sample),
            title,
            artist,
            album,
            duration,
            probed: true,
            cover_art,
            cover_art_mime,
        })
    }

    /// Probe metadata AND prepare for playback in a single file open.
    /// Returns the probed track and a ready-to-use PlaybackHandle.
    /// Use this when the track hasn't been probed yet to avoid opening the file twice.
    pub fn probe_and_open(path: String) -> Result<(Self, PlaybackHandle)> {
        let source = std::fs::File::open(&path)?;
        let mss = MediaSourceStream::new(Box::new(source), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = std::path::Path::new(&path).extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let mut format = symphonia::default::get_probe()
            .probe(&hint, mss, Default::default(), Default::default())?;

        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| anyhow::anyhow!("No audio track found in {}", path))?;
        let audio = track
            .codec_params
            .as_ref()
            .and_then(|c| c.audio())
            .ok_or_else(|| anyhow::anyhow!("No audio codec parameters in {}", path))?;
        let samplerate = audio.sample_rate.unwrap_or(44100);
        let channels = audio.channels.as_ref().map(|c| c.count()).unwrap_or(2);
        let bits_per_sample = audio.bits_per_sample.unwrap_or(16) as u16;
        let duration = track
            .time_base
            .unwrap_or_default()
            .calc_time_saturating(Timestamp::new(track.num_frames.unwrap_or(0) as i64));
        let audio_params = audio.clone();

        let metadata = format.metadata().skip_to_latest().cloned();

        let artist = find_std_tag(&metadata, TagField::Artist)
            .unwrap_or_else(|| "Unknown Artist".to_string());
        let title = find_std_tag(&metadata, TagField::Title)
            .unwrap_or_else(|| "Unknown Title".to_string());
        let album = find_std_tag(&metadata, TagField::Album)
            .unwrap_or_else(|| "Unknown Album".to_string());

        let (cover_art, cover_art_mime) = find_cover_art(&metadata);

        // AudioDecoderOptions::default() enables gapless: the decoder trims encoder
        // delay/padding frames (LAME/iTunSMPB) from the decoded buffer, so packet.dur
        // and track.num_frames are both net counts and stay consistent with elapsed time.
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&audio_params, &AudioDecoderOptions::default())?;

        let music_track = Self {
            path,
            sample: SampleRate(samplerate),
            channels,
            bits_per_sample: BitsPerSample(bits_per_sample),
            title,
            artist,
            album,
            duration,
            probed: true,
            cover_art,
            cover_art_mime,
        };

        let handle = PlaybackHandle { format, decoder };
        Ok((music_track, handle))
    }

    /// Open the file for playback — creates the FormatReader and Decoder on demand.
    /// Use this when the track has already been probed (metadata is cached).
    pub fn open_for_playback(&self) -> Result<PlaybackHandle> {
        let source = std::fs::File::open(&self.path)?;
        let mss = MediaSourceStream::new(Box::new(source), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = std::path::Path::new(&self.path).extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let format = symphonia::default::get_probe()
            .probe(&hint, mss, Default::default(), Default::default())?;

        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| anyhow::anyhow!("No audio track found in {}", self.path))?;
        let audio = track
            .codec_params
            .as_ref()
            .and_then(|c| c.audio())
            .ok_or_else(|| anyhow::anyhow!("No audio codec parameters in {}", self.path))?;
        // Gapless enabled (see probe_and_open): trims encoder delay/padding.
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(audio, &AudioDecoderOptions::default())?;

        Ok(PlaybackHandle { format, decoder })
    }

    pub fn info(&self) -> String {
        format!("{} - {}", self.bits_per_sample, self.sample)
    }

}

pub struct PlaybackHandle {
    pub format: Box<dyn FormatReader>,
    pub decoder: Box<dyn AudioDecoder>,
}

enum TagField {
    Artist,
    Title,
    Album,
}

/// Extract a standard tag value from the latest metadata revision, if present.
fn find_std_tag(
    metadata: &Option<symphonia::core::meta::MetadataRevision>,
    field: TagField,
) -> Option<String> {
    let tags = &metadata.as_ref()?.media.tags;
    tags.iter().find_map(|tag| match (&field, tag.std.as_ref()?) {
        (TagField::Artist, StandardTag::Artist(v)) => Some(v.to_string()),
        (TagField::Title, StandardTag::TrackTitle(v)) => Some(v.to_string()),
        (TagField::Album, StandardTag::Album(v)) => Some(v.to_string()),
        _ => None,
    })
}

/// Extract the front cover (or first available visual) from the latest metadata revision.
fn find_cover_art(
    metadata: &Option<symphonia::core::meta::MetadataRevision>,
) -> (Option<Arc<[u8]>>, Option<String>) {
    let Some(revision) = metadata.as_ref() else {
        return (None, None);
    };
    let visuals = &revision.media.visuals;
    let visual = visuals
        .iter()
        .find(|v| v.usage == Some(StandardVisualKey::FrontCover))
        .or_else(|| visuals.first());
    let cover_art = visual.map(|v| Arc::from(v.data.as_ref()));
    let cover_art_mime = visual.and_then(|v| v.media_type.clone());
    (cover_art, cover_art_mime)
}
