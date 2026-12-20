use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const DOTS_FORMAT: &str = "neothesia-explanation-dots";
pub const DOTS_VERSION: u32 = 1;
pub const MAX_DOTS: usize = 500;
pub const MAX_TEXT_CHARS: usize = 1200;
pub const BASE_MIN_GAP_NS: u64 = 100_000_000;
pub const MIN_GAP_PIXELS: f32 = 18.0;

#[derive(Debug, Clone)]
pub struct DotsState {
    pub visible: bool,
    pub dots: BTreeMap<u64, String>,
}

impl Default for DotsState {
    fn default() -> Self {
        Self {
            visible: true,
            dots: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SongMeta {
    pub sha256: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DotEntry {
    pub time_ns: u64,
    pub text: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct LocalPreferences {
    pub explanation_dots_visible: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DotsDocument {
    pub format: String,
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    pub song: SongMeta,
    pub dots: Vec<DotEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_preferences: Option<LocalPreferences>,
}

#[derive(Debug, Clone)]
pub struct ImportPreview {
    pub dots: BTreeMap<u64, String>,
    pub total_entries: usize,
    pub hash_matches: bool,
    pub source_song_name: Option<String>,
}

pub struct DocumentSongContext<'a> {
    pub song_hash: &'a str,
    pub song_name: &'a str,
    pub duration_ms: u64,
}

pub fn normalize_text(text: &str) -> Result<String, String> {
    if text
        .chars()
        .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
    {
        return Err("text contains unsupported control characters".into());
    }
    let normalized = text.trim();
    if normalized.is_empty() {
        return Err("text is empty".into());
    }
    let chars = normalized.chars().count();
    if chars > MAX_TEXT_CHARS {
        return Err(format!(
            "text is {chars} characters; maximum is {MAX_TEXT_CHARS}"
        ));
    }
    Ok(normalized.to_string())
}

pub fn duration_ns(duration_ms: u64) -> u64 {
    duration_ms.saturating_mul(1_000_000)
}

pub fn minimum_gap_ns(animation_speed: f32, scale_factor: f32) -> u64 {
    let speed = animation_speed.abs() / scale_factor.max(0.001);
    if speed <= f32::EPSILON {
        return BASE_MIN_GAP_NS;
    }
    let pixel_gap_ns = (MIN_GAP_PIXELS / speed * 1_000_000_000.0).ceil() as u64;
    BASE_MIN_GAP_NS.max(pixel_gap_ns)
}

pub fn validate_dot_map(
    dots: &BTreeMap<u64, String>,
    song_duration_ms: u64,
    min_gap_ns: u64,
) -> Result<(), String> {
    if dots.len() > MAX_DOTS {
        return Err(format!(
            "document contains {} dots; maximum is {MAX_DOTS}",
            dots.len()
        ));
    }

    let end_ns = duration_ns(song_duration_ms);
    let mut previous = None;
    for (time_ns, text) in dots {
        if *time_ns > end_ns {
            return Err(format!("dot at {time_ns} ns is beyond the song duration"));
        }
        normalize_text(text)?;
        if let Some(previous) = previous {
            if time_ns.saturating_sub(previous) < min_gap_ns {
                return Err(format!(
                    "dots at {previous} ns and {time_ns} ns violate the minimum spacing rule"
                ));
            }
        }
        previous = Some(*time_ns);
    }
    Ok(())
}

pub fn validate_document_shape(document: &DotsDocument) -> Result<(), String> {
    if document.format != DOTS_FORMAT {
        return Err(format!(
            "wrong format {:?}; expected {DOTS_FORMAT:?}",
            document.format
        ));
    }
    if document.version != DOTS_VERSION {
        return Err(format!(
            "unsupported explanation dot version {}; expected {DOTS_VERSION}",
            document.version
        ));
    }
    if document.dots.len() > MAX_DOTS {
        return Err(format!(
            "document contains {} dots; maximum is {MAX_DOTS}",
            document.dots.len()
        ));
    }
    for entry in &document.dots {
        normalize_text(&entry.text).map_err(|err| format!("dot at {} ns: {err}", entry.time_ns))?;
    }
    Ok(())
}

pub fn parse_document(content: &str) -> Result<DotsDocument, String> {
    let document: DotsDocument =
        serde_json::from_str(content).map_err(|err| format!("malformed JSON: {err}"))?;
    validate_document_shape(&document)?;
    Ok(document)
}

fn document_dot_map(
    document: &DotsDocument,
    song_duration_ms: u64,
    min_gap_ns: u64,
) -> Result<BTreeMap<u64, String>, String> {
    let mut dots = BTreeMap::new();
    for entry in &document.dots {
        let text = normalize_text(&entry.text)?;
        if dots.insert(entry.time_ns, text).is_some() {
            return Err(format!("duplicate dot at {} ns", entry.time_ns));
        }
    }
    validate_dot_map(&dots, song_duration_ms, min_gap_ns)?;
    Ok(dots)
}

pub fn parse_stored_state(
    content: &str,
    current_hash: &str,
    song_duration_ms: u64,
) -> Result<DotsState, String> {
    let document = parse_document(content)?;
    if document.song.sha256 != current_hash {
        return Err("stored document belongs to a different song hash".into());
    }
    let dots = document_dot_map(&document, song_duration_ms, BASE_MIN_GAP_NS)?;
    Ok(DotsState {
        visible: document
            .local_preferences
            .map(|prefs| prefs.explanation_dots_visible)
            .unwrap_or(true),
        dots,
    })
}

pub fn prepare_import(
    content: &str,
    current_hash: &str,
    song_duration_ms: u64,
    min_gap_ns: u64,
) -> Result<ImportPreview, String> {
    let document = parse_document(content)?;
    let dots = document_dot_map(&document, song_duration_ms, min_gap_ns)?;
    Ok(ImportPreview {
        total_entries: document.dots.len(),
        hash_matches: document.song.sha256 == current_hash,
        source_song_name: document.song.name.clone(),
        dots,
    })
}

pub fn build_document(
    state: &DotsState,
    song: DocumentSongContext<'_>,
    include_local_preferences: bool,
) -> DotsDocument {
    DotsDocument {
        format: DOTS_FORMAT.into(),
        version: DOTS_VERSION,
        created_by: Some(format!(
            "neothesia-explanation-dots {}",
            env!("CARGO_PKG_VERSION")
        )),
        song: SongMeta {
            sha256: song.song_hash.into(),
            name: Some(song.song_name.into()),
            duration_ms: Some(song.duration_ms),
        },
        dots: state
            .dots
            .iter()
            .map(|(time_ns, text)| DotEntry {
                time_ns: *time_ns,
                text: text.clone(),
            })
            .collect(),
        local_preferences: include_local_preferences.then_some(LocalPreferences {
            explanation_dots_visible: state.visible,
        }),
    }
}

pub fn encode_document(document: &DotsDocument) -> Result<String, String> {
    serde_json::to_string_pretty(document).map_err(|err| format!("JSON encoding failed: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> DocumentSongContext<'static> {
        DocumentSongContext {
            song_hash: "abc",
            song_name: "song.mid",
            duration_ms: 10_000,
        }
    }

    fn state() -> DotsState {
        let mut state = DotsState::default();
        state.dots.insert(1_000_000_000, "first\nline".to_string());
        state.dots.insert(2_000_000_000, "second".to_string());
        state.visible = false;
        state
    }

    #[test]
    fn document_round_trip_preserves_dots_and_visibility() {
        let document = build_document(&state(), context(), true);
        let encoded = encode_document(&document).unwrap();
        let loaded = parse_stored_state(&encoded, "abc", 10_000).unwrap();
        assert_eq!(loaded.dots.len(), 2);
        assert!(!loaded.visible);
    }

    #[test]
    fn export_omits_local_preferences() {
        let document = build_document(&state(), context(), false);
        assert!(document.local_preferences.is_none());
    }

    #[test]
    fn text_validation_trims_rejects_empty_and_controls() {
        assert_eq!(normalize_text("  hello\nworld  ").unwrap(), "hello\nworld");
        assert!(normalize_text("   ").is_err());
        assert!(normalize_text("bad\u{7f}").is_err());
    }

    #[test]
    fn spacing_and_duration_are_validated() {
        let mut dots = BTreeMap::new();
        dots.insert(0, "a".to_string());
        dots.insert(50_000_000, "b".to_string());
        assert!(validate_dot_map(&dots, 10_000, BASE_MIN_GAP_NS).is_err());

        let mut dots = BTreeMap::new();
        dots.insert(10_000_000_001, "after end".to_string());
        assert!(validate_dot_map(&dots, 10_000, BASE_MIN_GAP_NS).is_err());
    }

    #[test]
    fn import_is_atomic_for_invalid_files_and_reports_hash_match() {
        let document = build_document(&state(), context(), false);
        let encoded = encode_document(&document).unwrap();
        let preview = prepare_import(&encoded, "abc", 10_000, BASE_MIN_GAP_NS).unwrap();
        assert!(preview.hash_matches);
        assert_eq!(preview.total_entries, 2);

        let preview = prepare_import(&encoded, "different", 10_000, BASE_MIN_GAP_NS).unwrap();
        assert!(!preview.hash_matches);
        assert!(prepare_import("not json", "abc", 10_000, BASE_MIN_GAP_NS).is_err());
    }

    #[test]
    fn dynamic_gap_never_goes_below_base_gap() {
        assert_eq!(minimum_gap_ns(400.0, 1.0), BASE_MIN_GAP_NS);
        assert!(minimum_gap_ns(10.0, 1.0) > BASE_MIN_GAP_NS);
    }
}
