mod model;

use std::sync::Mutex;

use extism_pdk::{json, plugin_fn, FnResult};
use model::{
    build_document, duration_ns, encode_document, minimum_gap_ns, normalize_text,
    parse_stored_state, prepare_import, DocumentSongContext, DotsState, ImportPreview,
    MAX_TEXT_CHARS,
};
use neothesia_plugin_api::{
    KeyboardInput, OverlayAlign, OverlayCaret, OverlayCommand, OverlaySelection, PlaybackFrame,
    PluginAction, PluginCallResponse, PluginClipboardResult, PluginEvent, PluginExportResult,
    PluginHostInfo, PluginIcon, PluginImportResult, PluginLogLevel, PluginMouseButton,
    PointerInput, PointerPhase, ScrollInput, SongSummary, TextPointerInput, TextPointerPhase,
};

static STATE: Mutex<Option<RuntimeState>> = Mutex::new(None);

const MENU_ROW_H: f32 = 30.0;
const MENU_W: f32 = 270.0;
const POPUP_W: f32 = 460.0;
const VIEWER_H: f32 = 340.0;
const EDITOR_H: f32 = 350.0;
const DOT_DIAMETER: f32 = 14.0;
const DOT_HIT_RADIUS: f32 = 12.0;
const DOT_COMMAND_BUDGET: usize = 420;
const BODY_FONT_SIZE: f32 = 14.0;
const TEXT_INSET: f32 = 10.0;
const SCROLLBAR_RESERVE: f32 = 12.0;
const SCROLLBAR_WIDTH: f32 = 4.0;
const SCROLL_ESTIMATE_BOTTOM_PADDING: f32 = 14.0;

#[derive(Debug)]
struct RuntimeState {
    song_key: String,
    content_hash: String,
    song_name: String,
    duration_ms: u64,
    dots: DotsState,

    creation_active: bool,
    menu_open: bool,
    popup: Option<PopupState>,
    import_preview: Option<ImportPreview>,

    viewport_width: f32,
    viewport_height: f32,
    keyboard_top: f32,
    animation_speed: f32,
    scale_factor: f32,
    last_time_ms: f64,
}

impl RuntimeState {
    fn from_song(song: SongSummary) -> (Self, Option<String>) {
        let content_hash = song.content_hash.clone().unwrap_or_else(|| {
            song.song_key
                .strip_prefix("sha256:")
                .unwrap_or_default()
                .to_string()
        });

        let mut dots = DotsState::default();
        let mut storage_warning = None;
        if let Some(data) = song.plugin_data.as_deref() {
            match parse_stored_state(data, &content_hash, song.duration_ms) {
                Ok(loaded) => dots = loaded,
                Err(err) => {
                    storage_warning = Some(format!(
                        "stored explanation dots could not be loaded: {err}"
                    ));
                }
            }
        }

        (
            Self {
                song_key: song.song_key,
                content_hash,
                song_name: song.name,
                duration_ms: song.duration_ms,
                dots,
                creation_active: false,
                menu_open: false,
                popup: None,
                import_preview: None,
                viewport_width: 1280.0,
                viewport_height: 720.0,
                keyboard_top: 576.0,
                animation_speed: 400.0,
                scale_factor: 1.0,
                last_time_ms: 0.0,
            },
            storage_warning,
        )
    }
}

#[derive(Debug)]
struct PopupState {
    time_ns: u64,
    anchor_x: f32,
    anchor_y: f32,
    mode: PopupMode,
}

#[derive(Debug)]
enum PopupMode {
    Viewer(ViewerState),
    Editor(EditorState),
}

#[derive(Debug)]
struct ViewerState {
    confirm_delete: bool,
    scroll_y: f32,
    /// Selection focus byte index in the read-only explanation text.
    cursor: usize,
    selection_anchor: Option<usize>,
    mouse_selecting: bool,
}

#[derive(Debug)]
struct EditorState {
    draft: bool,
    text: String,
    /// Selection focus and caret byte index. It must always be a UTF-8 boundary.
    cursor: usize,
    /// Other end of the selection. When absent or equal to `cursor` there is no selection.
    selection_anchor: Option<usize>,
    mouse_selecting: bool,
    paste_pending: bool,
    error: Option<String>,
    scroll_y: f32,
    /// Whether the host should use exact shaped-text metrics to keep the caret visible.
    /// Manual wheel/page scrolling clears this until the caret moves or text changes.
    follow_caret: bool,
}

#[derive(Debug, Clone, Copy)]
struct RectF {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl RectF {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x <= self.x + self.w && y >= self.y && y <= self.y + self.h
    }
}

#[plugin_fn]
pub fn neothesia_plugin_init(input: String) -> FnResult<String> {
    let host: PluginHostInfo = json::from_str(&input)?;
    respond(vec![
        PluginAction::Log {
            level: PluginLogLevel::Info,
            message: format!(
                "explanation-dots initialized on {} {} using API {}",
                host.host_name, host.host_version, host.api_version
            ),
        },
        PluginAction::RegisterTopBarButton {
            button_id: "dots-menu".into(),
            label: String::new(),
            icon: Some(PluginIcon::ChatSquareText),
        },
    ])
}

#[plugin_fn]
pub fn neothesia_plugin_event(input: String) -> FnResult<String> {
    let event: PluginEvent = json::from_str(&input)?;
    let (actions, consume_input) = match event {
        PluginEvent::PluginEnabled => (Vec::new(), false),
        PluginEvent::SongSelected { song } | PluginEvent::SongLoaded { song } => {
            (song_selected_or_loaded(song), false)
        }
        PluginEvent::SongUnloaded { .. } => {
            *STATE.lock().unwrap() = None;
            (
                vec![
                    PluginAction::SetOverlay {
                        commands: Vec::new(),
                    },
                    PluginAction::SetUiOverlay {
                        commands: Vec::new(),
                    },
                    PluginAction::SetTopBarExpanded { expanded: false },
                ],
                false,
            )
        }
        PluginEvent::PlaybackFrame { frame } => (playback_frame(frame), false),
        PluginEvent::PointerInput { pointer } => pointer_input(pointer),
        PluginEvent::ScrollInput { input } => scroll_input(input),
        PluginEvent::KeyboardInput { input } => keyboard_input(input),
        PluginEvent::FileImportFinished { result, .. } => (import_finished(result), false),
        PluginEvent::FileExportFinished { result, .. } => (export_finished(result), false),
        PluginEvent::TopBarButtonClicked { button_id } if button_id == "dots-menu" => {
            (toggle_menu(), false)
        }
        PluginEvent::TopBarButtonClicked { .. } => (Vec::new(), false),
        PluginEvent::TextPointerInput { input } => text_pointer_input(input),
        PluginEvent::ClipboardTextFinished { result, .. } => {
            (clipboard_text_finished(result), false)
        }
        PluginEvent::TrackBadgeClicked { .. } => (Vec::new(), false),
    };

    respond_with(actions, consume_input)
}

#[plugin_fn]
pub fn neothesia_plugin_shutdown(_input: String) -> FnResult<String> {
    *STATE.lock().unwrap() = None;
    respond(Vec::new())
}

fn respond(actions: Vec<PluginAction>) -> FnResult<String> {
    respond_with(actions, false)
}

fn respond_with(actions: Vec<PluginAction>, consume_input: bool) -> FnResult<String> {
    Ok(json::to_string(&PluginCallResponse {
        actions,
        consume_input,
    })?)
}

fn song_selected_or_loaded(song: SongSummary) -> Vec<PluginAction> {
    let (state, storage_warning) = RuntimeState::from_song(song);
    let mut actions = topbar_sync_actions(&state);
    if let Some(warning) = storage_warning {
        actions.push(PluginAction::ShowStatus { message: warning });
    }
    *STATE.lock().unwrap() = Some(state);
    actions
}

fn playback_frame(frame: PlaybackFrame) -> Vec<PluginAction> {
    let mut guard = STATE.lock().unwrap();
    let Some(state) = guard.as_mut() else {
        return Vec::new();
    };
    if state.song_key != frame.song_key {
        return Vec::new();
    }

    state.viewport_width = frame.viewport_width;
    state.viewport_height = frame.viewport_height;
    state.keyboard_top = frame.keyboard_top;
    state.animation_speed = frame.animation_speed;
    state.scale_factor = frame.scale_factor;
    state.last_time_ms = frame.time_ms;

    let (content, ui) = build_overlays(state);
    vec![
        PluginAction::SetOverlay { commands: content },
        PluginAction::SetUiOverlay { commands: ui },
    ]
}

fn toggle_menu() -> Vec<PluginAction> {
    let mut guard = STATE.lock().unwrap();
    let Some(state) = guard.as_mut() else {
        return Vec::new();
    };

    state.menu_open = !state.menu_open;
    if state.menu_open {
        state.popup = None;
    }
    topbar_sync_actions(state)
}

fn pointer_input(pointer: PointerInput) -> (Vec<PluginAction>, bool) {
    if pointer.button != PluginMouseButton::Left {
        return (Vec::new(), false);
    }
    let trigger = pointer.phase == PointerPhase::Released;

    let mut guard = STATE.lock().unwrap();
    let Some(state) = guard.as_mut() else {
        return (Vec::new(), false);
    };
    if state.song_key != pointer.song_key {
        return (Vec::new(), false);
    }

    if state.import_preview.is_some() {
        let actions = if trigger {
            handle_import_pointer(state, pointer.x, pointer.y)
        } else {
            Vec::new()
        };
        return (actions, true);
    }

    if state.popup.is_some() {
        let actions = if trigger {
            handle_popup_pointer(state, pointer.x, pointer.y)
        } else {
            Vec::new()
        };
        return (actions, true);
    }

    if state.menu_open {
        let actions = if trigger {
            handle_menu_pointer(state, pointer.x, pointer.y)
        } else {
            Vec::new()
        };
        return (actions, true);
    }

    if state.dots.visible {
        if let Some(time_ns) = hit_dot(state, pointer.x, pointer.y) {
            let actions = if trigger {
                state.popup = Some(PopupState {
                    time_ns,
                    anchor_x: pointer.x,
                    anchor_y: pointer.y,
                    mode: PopupMode::Viewer(ViewerState {
                        confirm_delete: false,
                        scroll_y: 0.0,
                        cursor: 0,
                        selection_anchor: None,
                        mouse_selecting: false,
                    }),
                });
                Vec::new()
            } else {
                Vec::new()
            };
            return (actions, true);
        }
    }

    if state.creation_active {
        let actions = if trigger {
            create_draft(state, &pointer)
        } else {
            Vec::new()
        };
        return (actions, true);
    }

    (Vec::new(), false)
}

fn scroll_input(input: ScrollInput) -> (Vec<PluginAction>, bool) {
    let mut guard = STATE.lock().unwrap();
    let Some(state) = guard.as_mut() else {
        return (Vec::new(), false);
    };
    if state.song_key != input.song_key {
        return (Vec::new(), false);
    }

    // Modal dialogs own waterfall scrolling while open, even if the pointer is
    // outside their text area. This matches their pointer-input behavior and
    // prevents accidental interaction with UI visually underneath them.
    if state.import_preview.is_some() || state.menu_open {
        return (Vec::new(), true);
    }

    let Some(popup_ref) = state.popup.as_ref() else {
        return (Vec::new(), false);
    };
    let editor = matches!(popup_ref.mode, PopupMode::Editor(_));
    let layout = popup_layout(
        popup_ref.anchor_x,
        popup_ref.anchor_y,
        state.viewport_width,
        state.keyboard_top,
        editor,
    );
    if !layout.text_rect.contains(input.x, input.y) {
        return (Vec::new(), true);
    }

    let text_rect = popup_text_rect(&layout);
    let text = match &popup_ref.mode {
        PopupMode::Viewer(ViewerState {
            confirm_delete: false,
            ..
        }) => state
            .dots
            .dots
            .get(&popup_ref.time_ns)
            .cloned()
            .unwrap_or_default(),
        PopupMode::Editor(editor) => editor.text.clone(),
        _ => String::new(),
    };
    if text.is_empty() {
        return (Vec::new(), true);
    }

    let Some(popup) = state.popup.as_mut() else {
        return (Vec::new(), true);
    };
    match &mut popup.mode {
        PopupMode::Viewer(ViewerState {
            confirm_delete: false,
            scroll_y,
            ..
        }) => {
            *scroll_y = adjusted_scroll(*scroll_y, input.delta_y, &text, text_rect.w, text_rect.h);
        }
        PopupMode::Editor(editor) => {
            editor.scroll_y = adjusted_scroll(
                editor.scroll_y,
                input.delta_y,
                &text,
                text_rect.w,
                text_rect.h,
            );
            editor.follow_caret = false;
        }
        _ => {}
    }

    (Vec::new(), true)
}

fn keyboard_input(input: KeyboardInput) -> (Vec<PluginAction>, bool) {
    let mut guard = STATE.lock().unwrap();
    let Some(state) = guard.as_mut() else {
        return (Vec::new(), false);
    };
    if state.song_key != input.song_key {
        return (Vec::new(), false);
    }

    if state.import_preview.is_some() {
        if input.phase == PointerPhase::Released {
            match input.key.as_str() {
                "escape" => {
                    state.import_preview = None;
                    return (Vec::new(), true);
                }
                "enter" => return (commit_import(state), true),
                _ => {}
            }
        }
        return (Vec::new(), true);
    }

    if state.popup.is_some() {
        let editor_active = matches!(
            state.popup.as_ref().map(|popup| &popup.mode),
            Some(PopupMode::Editor(_))
        );
        if editor_active {
            return handle_editor_keyboard(state, &input);
        }

        if primary_modifier(&input) && matches!(input.key.as_str(), "a" | "c" | "x" | "v") {
            return handle_viewer_shortcut_key(state, &input);
        }

        if matches!(
            input.key.as_str(),
            "arrow_up" | "arrow_down" | "page_up" | "page_down" | "home" | "end"
        ) {
            if input.phase == PointerPhase::Pressed {
                handle_viewer_scroll_key(state, &input.key);
            }
            return (Vec::new(), true);
        }
        if input.key == "escape" {
            if input.phase == PointerPhase::Released {
                state.popup = None;
            }
            return (Vec::new(), true);
        }
        return (Vec::new(), false);
    }

    if state.menu_open && input.key == "escape" {
        if input.phase == PointerPhase::Released {
            state.menu_open = false;
            return (topbar_sync_actions(state), true);
        }
        return (Vec::new(), true);
    }

    (Vec::new(), false)
}

fn import_finished(result: PluginImportResult) -> Vec<PluginAction> {
    let mut guard = STATE.lock().unwrap();
    let Some(state) = guard.as_mut() else {
        return Vec::new();
    };

    match result {
        PluginImportResult::Loaded { content } => {
            let gap = minimum_gap_ns(state.animation_speed, state.scale_factor);
            match prepare_import(&content, &state.content_hash, state.duration_ms, gap) {
                Ok(preview) => {
                    state.popup = None;
                    state.menu_open = false;
                    state.import_preview = Some(preview);
                    let mut actions = topbar_sync_actions(state);
                    actions.push(PluginAction::ShowStatus {
                        message: "Review the explanation dot import".into(),
                    });
                    actions
                }
                Err(err) => vec![PluginAction::ShowStatus {
                    message: format!("Explanation dot import failed: {err}"),
                }],
            }
        }
        PluginImportResult::Canceled => Vec::new(),
        PluginImportResult::Failed { message } => vec![PluginAction::ShowStatus {
            message: format!("Explanation dot import failed: {message}"),
        }],
    }
}

fn export_finished(result: PluginExportResult) -> Vec<PluginAction> {
    let message = match result {
        PluginExportResult::Saved => "Explanation dots exported".into(),
        PluginExportResult::Canceled => return Vec::new(),
        PluginExportResult::Failed { message } => {
            format!("Explanation dot export failed: {message}")
        }
    };
    vec![PluginAction::ShowStatus { message }]
}

fn handle_menu_pointer(state: &mut RuntimeState, x: f32, y: f32) -> Vec<PluginAction> {
    let menu = menu_rect(state.viewport_width);
    if !menu.contains(x, y) {
        state.menu_open = false;
        return topbar_sync_actions(state);
    }

    let Some(row) = menu_row_at(menu, x, y) else {
        return Vec::new();
    };

    match row {
        0 => toggle_creation(state),
        1 => toggle_visibility(state),
        2 => {
            state.menu_open = false;
            let mut actions = topbar_sync_actions(state);
            actions.push(PluginAction::RequestImport {
                request_id: "dots-import".into(),
                filter_name: "Explanation dots".into(),
                extensions: vec!["json".into()],
            });
            actions
        }
        3 => {
            state.menu_open = false;
            let mut actions = topbar_sync_actions(state);
            actions.extend(export_request_actions(state));
            actions
        }
        _ => Vec::new(),
    }
}

fn toggle_creation(state: &mut RuntimeState) -> Vec<PluginAction> {
    state.creation_active = !state.creation_active;
    state.import_preview = None;

    let mut actions = Vec::new();
    if state.creation_active && !state.dots.visible {
        state.dots.visible = true;
        actions.extend(storage_actions(state));
    }
    actions.push(PluginAction::ShowStatus {
        message: if state.creation_active {
            "Explanation dot creation active: click a waterfall timestamp".into()
        } else {
            "Explanation dot creation inactive".into()
        },
    });
    actions
}

fn toggle_visibility(state: &mut RuntimeState) -> Vec<PluginAction> {
    state.dots.visible = !state.dots.visible;
    if !state.dots.visible {
        state.creation_active = false;
    }
    let mut actions = storage_actions(state);
    actions.push(PluginAction::ShowStatus {
        message: format!(
            "Explanation dots {}",
            if state.dots.visible {
                "shown"
            } else {
                "hidden"
            }
        ),
    });
    actions
}

fn create_draft(state: &mut RuntimeState, pointer: &PointerInput) -> Vec<PluginAction> {
    if pointer.waterfall_time_ns < 0 {
        return vec![PluginAction::ShowStatus {
            message: "Explanation dots cannot be created before the song start".into(),
        }];
    }
    let time_ns = pointer.waterfall_time_ns as u64;
    if time_ns > duration_ns(state.duration_ms) {
        return vec![PluginAction::ShowStatus {
            message: "Explanation dots cannot be created after the song end".into(),
        }];
    }

    let gap = minimum_gap_ns(state.animation_speed, state.scale_factor);
    if state
        .dots
        .dots
        .keys()
        .any(|existing| (*existing as i128 - time_ns as i128).unsigned_abs() < gap as u128)
    {
        return vec![PluginAction::ShowStatus {
            message: format!(
                "Explanation dots must be at least {} ms apart",
                gap / 1_000_000
            ),
        }];
    }

    state.popup = Some(PopupState {
        time_ns,
        anchor_x: pointer.x,
        anchor_y: pointer.y,
        mode: PopupMode::Editor(EditorState {
            draft: true,
            text: String::new(),
            cursor: 0,
            selection_anchor: None,
            mouse_selecting: false,
            paste_pending: false,
            error: None,
            scroll_y: 0.0,
            follow_caret: true,
        }),
    });
    vec![PluginAction::ShowStatus {
        message: "Write the explanation, then save it".into(),
    }]
}

fn handle_popup_pointer(state: &mut RuntimeState, x: f32, y: f32) -> Vec<PluginAction> {
    let Some(popup) = state.popup.as_ref() else {
        return Vec::new();
    };
    let editor = matches!(popup.mode, PopupMode::Editor(_));
    let layout = popup_layout(
        popup.anchor_x,
        popup.anchor_y,
        state.viewport_width,
        state.keyboard_top,
        editor,
    );

    if !layout.panel.contains(x, y) {
        state.popup = None;
        return Vec::new();
    }

    if editor {
        if layout.secondary_button.contains(x, y) {
            state.popup = None;
            return Vec::new();
        }
        if layout.primary_button.contains(x, y) {
            return save_editor(state);
        }
        return Vec::new();
    }

    let confirm_delete = matches!(
        state.popup.as_ref().map(|popup| &popup.mode),
        Some(PopupMode::Viewer(ViewerState {
            confirm_delete: true,
            ..
        }))
    );

    if layout.primary_button.contains(x, y) {
        if confirm_delete {
            return delete_dot(state);
        }
        if let Some(popup) = state.popup.as_mut() {
            if let PopupMode::Viewer(ViewerState { confirm_delete, .. }) = &mut popup.mode {
                *confirm_delete = true;
            }
        }
        return Vec::new();
    }

    if layout.secondary_button.contains(x, y) {
        if confirm_delete {
            if let Some(popup) = state.popup.as_mut() {
                if let PopupMode::Viewer(ViewerState { confirm_delete, .. }) = &mut popup.mode {
                    *confirm_delete = false;
                }
            }
        } else {
            state.popup = None;
        }
        return Vec::new();
    }

    if !confirm_delete && layout.edit_button.contains(x, y) {
        let Some(popup) = state.popup.as_mut() else {
            return Vec::new();
        };
        let text = state
            .dots
            .dots
            .get(&popup.time_ns)
            .cloned()
            .unwrap_or_default();
        let cursor = text.len();
        popup.mode = PopupMode::Editor(EditorState {
            draft: false,
            text,
            cursor,
            selection_anchor: None,
            mouse_selecting: false,
            paste_pending: false,
            error: None,
            scroll_y: 0.0,
            follow_caret: true,
        });
    }

    Vec::new()
}

fn delete_dot(state: &mut RuntimeState) -> Vec<PluginAction> {
    let Some(popup) = state.popup.take() else {
        return Vec::new();
    };
    if state.dots.dots.remove(&popup.time_ns).is_none() {
        return Vec::new();
    }
    let mut actions = storage_actions(state);
    actions.push(PluginAction::ShowStatus {
        message: "Explanation dot deleted".into(),
    });
    actions
}

fn save_editor(state: &mut RuntimeState) -> Vec<PluginAction> {
    let extracted = state.popup.as_mut().and_then(|popup| {
        let PopupMode::Editor(editor) = &mut popup.mode else {
            return None;
        };
        match normalize_text(&editor.text) {
            Ok(text) => Some((popup.time_ns, editor.draft, text)),
            Err(err) => {
                editor.error = Some(err);
                None
            }
        }
    });
    let Some((time_ns, draft, text)) = extracted else {
        return Vec::new();
    };

    state.dots.dots.insert(time_ns, text);
    state.popup = None;
    let mut actions = storage_actions(state);
    actions.push(PluginAction::ShowStatus {
        message: if draft {
            "Explanation dot created".into()
        } else {
            "Explanation dot updated".into()
        },
    });
    actions
}

fn primary_modifier(input: &KeyboardInput) -> bool {
    input.ctrl || input.super_key
}

fn handle_viewer_shortcut_key(
    state: &mut RuntimeState,
    input: &KeyboardInput,
) -> (Vec<PluginAction>, bool) {
    if input.phase != PointerPhase::Pressed {
        return (Vec::new(), true);
    }

    let Some(popup_ref) = state.popup.as_ref() else {
        return (Vec::new(), true);
    };
    let text = state
        .dots
        .dots
        .get(&popup_ref.time_ns)
        .cloned()
        .unwrap_or_default();
    let Some(popup) = state.popup.as_mut() else {
        return (Vec::new(), true);
    };
    let PopupMode::Viewer(viewer) = &mut popup.mode else {
        return (Vec::new(), true);
    };
    if viewer.confirm_delete {
        return (Vec::new(), true);
    }

    let mut actions = Vec::new();
    match input.key.as_str() {
        "a" => {
            viewer.selection_anchor = Some(0);
            viewer.cursor = text.len();
        }
        "c" => {
            if let Some((start, end)) = viewer_selection_range(viewer) {
                actions.push(PluginAction::SetClipboardText {
                    text: text[start..end].to_string(),
                });
            }
        }
        // A viewer is read-only. Cut/paste shortcuts are consumed so they do not
        // leak into Neothesia's PC-keyboard MIDI mapping, but they intentionally
        // do not mutate the explanation.
        "x" | "v" => {}
        _ => {}
    }
    (actions, true)
}

fn handle_editor_keyboard(
    state: &mut RuntimeState,
    input: &KeyboardInput,
) -> (Vec<PluginAction>, bool) {
    let shortcut = primary_modifier(input) && matches!(input.key.as_str(), "a" | "c" | "x" | "v");
    let relevant = shortcut
        || matches!(
            input.key.as_str(),
            "escape"
                | "enter"
                | "space"
                | "backspace"
                | "delete"
                | "arrow_left"
                | "arrow_right"
                | "arrow_up"
                | "arrow_down"
                | "page_up"
                | "page_down"
                | "home"
                | "end"
        )
        || input.text.is_some();
    if !relevant {
        return (Vec::new(), false);
    }
    if input.phase != PointerPhase::Pressed {
        return (Vec::new(), true);
    }

    if input.key == "escape" {
        state.popup = None;
        return (Vec::new(), true);
    }

    let Some(popup_ref) = state.popup.as_ref() else {
        return (Vec::new(), true);
    };
    let layout = popup_layout(
        popup_ref.anchor_x,
        popup_ref.anchor_y,
        state.viewport_width,
        state.keyboard_top,
        true,
    );
    let text_rect = popup_text_rect(&layout);

    let Some(popup) = state.popup.as_mut() else {
        return (Vec::new(), true);
    };
    let PopupMode::Editor(editor) = &mut popup.mode else {
        return (Vec::new(), true);
    };

    let mut actions = Vec::new();
    if primary_modifier(input) {
        match input.key.as_str() {
            "a" => {
                editor.selection_anchor = Some(0);
                editor.cursor = editor.text.len();
                editor.follow_caret = true;
            }
            "c" => {
                if let Some(text) = selected_editor_text(editor) {
                    actions.push(PluginAction::SetClipboardText { text });
                }
            }
            "x" => {
                if let Some(text) = selected_editor_text(editor) {
                    actions.push(PluginAction::SetClipboardText { text });
                    delete_editor_selection(editor);
                }
            }
            "v" if !editor.paste_pending => {
                editor.paste_pending = true;
                actions.push(PluginAction::RequestClipboardText {
                    request_id: "editor-paste".into(),
                });
            }
            _ => {}
        }
        if editor.follow_caret {
            ensure_editor_caret_visible(editor, text_rect.w, text_rect.h);
        }
        return (actions, true);
    }

    match input.key.as_str() {
        "enter" => insert_editor_text(editor, "\n"),
        "backspace" => {
            if !delete_editor_selection(editor) {
                editor_backspace(editor);
            }
        }
        "delete" => {
            if !delete_editor_selection(editor) {
                editor_delete(editor);
            }
        }
        "arrow_left" => {
            let target = if !input.shift {
                editor_selection_range(editor)
                    .map(|(start, _)| start)
                    .unwrap_or_else(|| previous_char_boundary(&editor.text, editor.cursor))
            } else {
                previous_char_boundary(&editor.text, editor.cursor)
            };
            set_editor_cursor(editor, target, input.shift);
        }
        "arrow_right" => {
            let target = if !input.shift {
                editor_selection_range(editor)
                    .map(|(_, end)| end)
                    .unwrap_or_else(|| next_char_boundary(&editor.text, editor.cursor))
            } else {
                next_char_boundary(&editor.text, editor.cursor)
            };
            set_editor_cursor(editor, target, input.shift);
        }
        "arrow_up" => move_editor_cursor_vertical(editor, text_rect.w, false, input.shift),
        "arrow_down" => move_editor_cursor_vertical(editor, text_rect.w, true, input.shift),
        "page_up" => {
            editor.scroll_y = adjusted_scroll(
                editor.scroll_y,
                text_rect.h * 0.9,
                &editor.text,
                text_rect.w,
                text_rect.h,
            );
            editor.follow_caret = false;
        }
        "page_down" => {
            editor.scroll_y = adjusted_scroll(
                editor.scroll_y,
                -text_rect.h * 0.9,
                &editor.text,
                text_rect.w,
                text_rect.h,
            );
            editor.follow_caret = false;
        }
        "home" => set_editor_cursor(editor, 0, input.shift),
        "end" => set_editor_cursor(editor, editor.text.len(), input.shift),
        _ => {
            if !input.ctrl && !input.alt && !input.super_key {
                if let Some(text) = &input.text {
                    insert_editor_text(editor, text);
                } else if input.key == "space" {
                    insert_editor_text(editor, " ");
                }
            }
        }
    }
    if editor.follow_caret {
        ensure_editor_caret_visible(editor, text_rect.w, text_rect.h);
    } else {
        editor.scroll_y = editor.scroll_y.clamp(
            0.0,
            estimated_max_scroll(&editor.text, text_rect.w, text_rect.h),
        );
    }

    (actions, true)
}

fn ordered_selection_range(anchor: Option<usize>, cursor: usize) -> Option<(usize, usize)> {
    let anchor = anchor?;
    if anchor == cursor {
        None
    } else if anchor < cursor {
        Some((anchor, cursor))
    } else {
        Some((cursor, anchor))
    }
}

fn editor_selection_range(editor: &EditorState) -> Option<(usize, usize)> {
    ordered_selection_range(editor.selection_anchor, editor.cursor)
}

fn viewer_selection_range(viewer: &ViewerState) -> Option<(usize, usize)> {
    ordered_selection_range(viewer.selection_anchor, viewer.cursor)
}

fn selected_editor_text(editor: &EditorState) -> Option<String> {
    let (start, end) = editor_selection_range(editor)?;
    Some(editor.text[start..end].to_string())
}

fn editor_overlay_selection(editor: &EditorState) -> Option<OverlaySelection> {
    overlay_selection(editor_selection_range(editor))
}

fn viewer_overlay_selection(viewer: &ViewerState) -> Option<OverlaySelection> {
    overlay_selection(viewer_selection_range(viewer))
}

fn overlay_selection(range: Option<(usize, usize)>) -> Option<OverlaySelection> {
    let (start, end) = range?;
    Some(OverlaySelection {
        start,
        end,
        color: [72, 132, 232, 105],
    })
}

fn delete_editor_selection(editor: &mut EditorState) -> bool {
    let Some((start, end)) = editor_selection_range(editor) else {
        return false;
    };
    editor.text.replace_range(start..end, "");
    editor.cursor = start;
    editor.selection_anchor = None;
    editor.error = None;
    editor.follow_caret = true;
    true
}

fn set_editor_cursor(editor: &mut EditorState, cursor: usize, extend_selection: bool) {
    if extend_selection {
        if editor.selection_anchor.is_none() {
            editor.selection_anchor = Some(editor.cursor);
        }
    } else {
        editor.selection_anchor = None;
    }
    editor.cursor = cursor;
    editor.follow_caret = true;
}

fn text_pointer_input(input: TextPointerInput) -> (Vec<PluginAction>, bool) {
    let mut guard = STATE.lock().unwrap();
    let Some(state) = guard.as_mut() else {
        return (Vec::new(), false);
    };
    if state.song_key != input.song_key {
        return (Vec::new(), false);
    }

    let Some(popup_ref) = state.popup.as_ref() else {
        return (Vec::new(), true);
    };
    let editor_mode = matches!(popup_ref.mode, PopupMode::Editor(_));
    let layout = popup_layout(
        popup_ref.anchor_x,
        popup_ref.anchor_y,
        state.viewport_width,
        state.keyboard_top,
        editor_mode,
    );
    let text_rect = popup_text_rect(&layout);
    let viewer_text = match &popup_ref.mode {
        PopupMode::Viewer(ViewerState {
            confirm_delete: false,
            ..
        }) => state
            .dots
            .dots
            .get(&popup_ref.time_ns)
            .cloned()
            .unwrap_or_default(),
        _ => String::new(),
    };

    let Some(popup) = state.popup.as_mut() else {
        return (Vec::new(), true);
    };
    match &mut popup.mode {
        PopupMode::Editor(editor) => {
            let byte_index = input.byte_index.min(editor.text.len());
            match input.phase {
                TextPointerPhase::Pressed => {
                    if input.shift {
                        set_editor_cursor(editor, byte_index, true);
                    } else {
                        editor.cursor = byte_index;
                        // Keep the press position as an anchor even though it initially equals
                        // the cursor; subsequent drag events turn it into the selection.
                        editor.selection_anchor = Some(byte_index);
                        editor.follow_caret = true;
                    }
                    editor.mouse_selecting = true;
                }
                TextPointerPhase::Dragged => {
                    if editor.mouse_selecting {
                        if editor.selection_anchor.is_none() {
                            editor.selection_anchor = Some(editor.cursor);
                        }
                        editor.cursor = byte_index;
                        editor.follow_caret = true;
                    }
                }
                TextPointerPhase::Released => {
                    if editor.mouse_selecting {
                        editor.cursor = byte_index;
                        if editor.selection_anchor == Some(editor.cursor) {
                            editor.selection_anchor = None;
                        }
                        editor.follow_caret = true;
                    }
                    editor.mouse_selecting = false;
                }
            }
            ensure_editor_caret_visible(editor, text_rect.w, text_rect.h);
        }
        PopupMode::Viewer(viewer) => {
            if viewer.confirm_delete {
                return (Vec::new(), true);
            }
            let byte_index = input.byte_index.min(viewer_text.len());
            match input.phase {
                TextPointerPhase::Pressed => {
                    if input.shift {
                        if viewer.selection_anchor.is_none() {
                            viewer.selection_anchor = Some(viewer.cursor);
                        }
                        viewer.cursor = byte_index;
                    } else {
                        viewer.cursor = byte_index;
                        viewer.selection_anchor = Some(byte_index);
                    }
                    viewer.mouse_selecting = true;
                }
                TextPointerPhase::Dragged => {
                    if viewer.mouse_selecting {
                        if viewer.selection_anchor.is_none() {
                            viewer.selection_anchor = Some(viewer.cursor);
                        }
                        viewer.cursor = byte_index;
                        ensure_viewer_cursor_visible(
                            viewer,
                            &viewer_text,
                            text_rect.w,
                            text_rect.h,
                        );
                    }
                }
                TextPointerPhase::Released => {
                    if viewer.mouse_selecting {
                        viewer.cursor = byte_index;
                        if viewer.selection_anchor == Some(viewer.cursor) {
                            viewer.selection_anchor = None;
                        }
                    }
                    viewer.mouse_selecting = false;
                }
            }
        }
    }
    (Vec::new(), true)
}

fn ensure_viewer_cursor_visible(
    viewer: &mut ViewerState,
    text: &str,
    width: f32,
    viewport_height: f32,
) {
    let lines = estimate_wrapped_lines(text, width, BODY_FONT_SIZE);
    let content_height = lines.len() as f32 * BODY_FONT_SIZE + SCROLL_ESTIMATE_BOTTOM_PADDING;
    let max_scroll = (content_height - viewport_height).max(0.0);
    viewer.scroll_y = viewer.scroll_y.clamp(0.0, max_scroll);

    let line_index = visual_line_for_byte(&lines, viewer.cursor).unwrap_or(0) as f32;
    let cursor_top = line_index * BODY_FONT_SIZE;
    let cursor_bottom = cursor_top + BODY_FONT_SIZE;
    let margin = 2.0;
    if cursor_top < viewer.scroll_y + margin {
        viewer.scroll_y = cursor_top - margin;
    } else if cursor_bottom > viewer.scroll_y + viewport_height - margin {
        viewer.scroll_y = cursor_bottom - viewport_height + margin;
    }
    viewer.scroll_y = viewer.scroll_y.clamp(0.0, max_scroll);
}

fn clipboard_text_finished(result: PluginClipboardResult) -> Vec<PluginAction> {
    let mut guard = STATE.lock().unwrap();
    let Some(state) = guard.as_mut() else {
        return Vec::new();
    };

    let Some(popup_ref) = state.popup.as_ref() else {
        return Vec::new();
    };
    let layout = popup_layout(
        popup_ref.anchor_x,
        popup_ref.anchor_y,
        state.viewport_width,
        state.keyboard_top,
        true,
    );
    let text_rect = popup_text_rect(&layout);

    let Some(popup) = state.popup.as_mut() else {
        return Vec::new();
    };
    let PopupMode::Editor(editor) = &mut popup.mode else {
        return Vec::new();
    };
    if !editor.paste_pending {
        return Vec::new();
    }
    editor.paste_pending = false;

    match result {
        PluginClipboardResult::Loaded { content } => {
            insert_editor_text(editor, &content);
            ensure_editor_caret_visible(editor, text_rect.w, text_rect.h);
            Vec::new()
        }
        PluginClipboardResult::Failed { message } => vec![PluginAction::ShowStatus {
            message: format!("Clipboard paste failed: {message}"),
        }],
    }
}

fn handle_viewer_scroll_key(state: &mut RuntimeState, key: &str) {
    let Some(popup_ref) = state.popup.as_ref() else {
        return;
    };
    let layout = popup_layout(
        popup_ref.anchor_x,
        popup_ref.anchor_y,
        state.viewport_width,
        state.keyboard_top,
        false,
    );
    let text_rect = popup_text_rect(&layout);
    let text = state
        .dots
        .dots
        .get(&popup_ref.time_ns)
        .cloned()
        .unwrap_or_default();

    let Some(popup) = state.popup.as_mut() else {
        return;
    };
    let PopupMode::Viewer(ViewerState {
        confirm_delete: false,
        scroll_y,
        ..
    }) = &mut popup.mode
    else {
        return;
    };

    match key {
        "home" => *scroll_y = 0.0,
        "end" => *scroll_y = estimated_max_scroll(&text, text_rect.w, text_rect.h),
        "arrow_up" => {
            *scroll_y = adjusted_scroll(
                *scroll_y,
                BODY_FONT_SIZE * 2.0,
                &text,
                text_rect.w,
                text_rect.h,
            );
        }
        "arrow_down" => {
            *scroll_y = adjusted_scroll(
                *scroll_y,
                -BODY_FONT_SIZE * 2.0,
                &text,
                text_rect.w,
                text_rect.h,
            );
        }
        "page_up" => {
            *scroll_y = adjusted_scroll(
                *scroll_y,
                text_rect.h * 0.9,
                &text,
                text_rect.w,
                text_rect.h,
            );
        }
        "page_down" => {
            *scroll_y = adjusted_scroll(
                *scroll_y,
                -text_rect.h * 0.9,
                &text,
                text_rect.w,
                text_rect.h,
            );
        }
        _ => {}
    }
}

fn move_editor_cursor_vertical(
    editor: &mut EditorState,
    width: f32,
    down: bool,
    extend_selection: bool,
) {
    let lines = estimate_wrapped_lines(&editor.text, width, BODY_FONT_SIZE);
    let Some(current) = visual_line_for_byte(&lines, editor.cursor) else {
        return;
    };
    let target = if down {
        (current + 1).min(lines.len().saturating_sub(1))
    } else {
        current.saturating_sub(1)
    };
    if target == current {
        return;
    }

    let (current_start, _) = lines[current];
    let column = editor.text[current_start..editor.cursor].chars().count();
    let (target_start, target_end) = lines[target];
    let cursor = byte_index_for_char_column(&editor.text, target_start, target_end, column);
    set_editor_cursor(editor, cursor, extend_selection);
}

fn byte_index_for_char_column(text: &str, start: usize, end: usize, column: usize) -> usize {
    let mut position = start;
    for _ in 0..column {
        if position >= end {
            break;
        }
        position += text[position..end].chars().next().unwrap().len_utf8();
    }
    position
}

fn insert_editor_text(editor: &mut EditorState, insertion: &str) {
    let insertion: String = insertion
        .chars()
        .filter(|ch| !ch.is_control() || *ch == '\n' || *ch == '\t')
        .collect();
    if insertion.is_empty() {
        return;
    }

    let selection = editor_selection_range(editor);
    let removed_chars = selection
        .map(|(start, end)| editor.text[start..end].chars().count())
        .unwrap_or(0);
    let new_len = editor.text.chars().count() - removed_chars + insertion.chars().count();
    if new_len > MAX_TEXT_CHARS {
        editor.error = Some(format!("maximum length is {MAX_TEXT_CHARS} characters"));
        return;
    }

    if let Some((start, end)) = selection {
        editor.text.replace_range(start..end, &insertion);
        editor.cursor = start + insertion.len();
    } else {
        editor.text.insert_str(editor.cursor, &insertion);
        editor.cursor += insertion.len();
    }
    editor.selection_anchor = None;
    editor.error = None;
    editor.follow_caret = true;
}

fn previous_char_boundary(text: &str, cursor: usize) -> usize {
    text[..cursor]
        .chars()
        .next_back()
        .map(|ch| cursor - ch.len_utf8())
        .unwrap_or(0)
}

fn next_char_boundary(text: &str, cursor: usize) -> usize {
    text[cursor..]
        .chars()
        .next()
        .map(|ch| cursor + ch.len_utf8())
        .unwrap_or(text.len())
}

fn editor_backspace(editor: &mut EditorState) {
    let start = previous_char_boundary(&editor.text, editor.cursor);
    if start != editor.cursor {
        editor.text.replace_range(start..editor.cursor, "");
        editor.cursor = start;
        editor.selection_anchor = None;
        editor.error = None;
        editor.follow_caret = true;
    }
}

fn editor_delete(editor: &mut EditorState) {
    let end = next_char_boundary(&editor.text, editor.cursor);
    if end != editor.cursor {
        editor.text.replace_range(editor.cursor..end, "");
        editor.selection_anchor = None;
        editor.error = None;
        editor.follow_caret = true;
    }
}

fn handle_import_pointer(state: &mut RuntimeState, x: f32, y: f32) -> Vec<PluginAction> {
    let Some(preview) = state.import_preview.as_ref() else {
        return Vec::new();
    };
    let layout = import_dialog_layout(
        state.viewport_width,
        state.keyboard_top,
        !preview.hash_matches,
    );

    if layout.import_button.contains(x, y) {
        return commit_import(state);
    }
    if layout.cancel_button.contains(x, y) || !layout.panel.contains(x, y) {
        state.import_preview = None;
    }
    Vec::new()
}

fn commit_import(state: &mut RuntimeState) -> Vec<PluginAction> {
    let Some(preview) = state.import_preview.take() else {
        return Vec::new();
    };

    let count = preview.dots.len();
    state.dots.dots = preview.dots;
    state.popup = None;

    let mut actions = storage_actions(state);
    actions.push(PluginAction::ShowStatus {
        message: format!("Imported {count} explanation dots"),
    });
    actions
}

fn document_context(state: &RuntimeState) -> DocumentSongContext<'_> {
    DocumentSongContext {
        song_hash: &state.content_hash,
        song_name: &state.song_name,
        duration_ms: state.duration_ms,
    }
}

fn export_request_actions(state: &RuntimeState) -> Vec<PluginAction> {
    let document = build_document(&state.dots, document_context(state), false);
    match encode_document(&document) {
        Ok(data) => vec![PluginAction::RequestExport {
            request_id: "dots-export".into(),
            suggested_file_name: export_file_name(&state.song_name),
            data,
        }],
        Err(err) => vec![PluginAction::ShowStatus {
            message: format!("Explanation dot export failed: {err}"),
        }],
    }
}

fn storage_actions(state: &RuntimeState) -> Vec<PluginAction> {
    let document = build_document(&state.dots, document_context(state), true);
    match encode_document(&document) {
        Ok(data) => vec![PluginAction::SaveSongData { data }],
        Err(err) => vec![
            PluginAction::Log {
                level: PluginLogLevel::Error,
                message: format!("failed to encode explanation dot storage: {err}"),
            },
            PluginAction::ShowStatus {
                message: "Explanation dots could not be saved".into(),
            },
        ],
    }
}

fn topbar_sync_actions(state: &RuntimeState) -> Vec<PluginAction> {
    vec![
        PluginAction::RegisterTopBarButton {
            button_id: "dots-menu".into(),
            label: String::new(),
            icon: Some(PluginIcon::ChatSquareText),
        },
        PluginAction::SetTopBarExpanded {
            expanded: state.menu_open,
        },
    ]
}

fn export_file_name(song_name: &str) -> String {
    let stem = song_name
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(song_name);
    let stem = stem
        .chars()
        .map(|ch| {
            if matches!(ch, '/' | '\\') || ch.is_control() {
                '_'
            } else {
                ch
            }
        })
        .collect::<String>();
    format!("{}.explanation-dots.json", stem.trim().trim_matches('.'))
}

fn dot_center_x(viewport_width: f32) -> f32 {
    viewport_width - 17.0
}

fn dot_y(state: &RuntimeState, time_ns: u64) -> f32 {
    let dot_time = time_ns as f64 / 1_000_000_000.0;
    let current_time = state.last_time_ms / 1000.0;
    let speed = state.animation_speed as f64 / state.scale_factor.max(0.001) as f64;
    (state.keyboard_top as f64 - (dot_time - current_time) * speed) as f32
}

fn hit_dot(state: &RuntimeState, x: f32, y: f32) -> Option<u64> {
    let center_x = dot_center_x(state.viewport_width);
    state.dots.dots.keys().rev().copied().find(|time_ns| {
        let dot_y = dot_y(state, *time_ns);
        if dot_y < 72.0 || dot_y > state.keyboard_top + DOT_HIT_RADIUS {
            return false;
        }
        let dx = x - center_x;
        let dy = y - dot_y;
        dx * dx + dy * dy <= DOT_HIT_RADIUS * DOT_HIT_RADIUS
    })
}

fn adjusted_scroll(
    current: f32,
    delta_y: f32,
    text: &str,
    width: f32,
    viewport_height: f32,
) -> f32 {
    let max_scroll = estimated_max_scroll(text, width, viewport_height);
    // winit's positive delta means scroll up. In content-offset terms that moves
    // the viewport toward the start, so the sign is intentionally inverted here.
    (current - delta_y).clamp(0.0, max_scroll)
}

fn estimated_max_scroll(text: &str, width: f32, viewport_height: f32) -> f32 {
    let line_count = estimate_wrapped_lines(text, width, BODY_FONT_SIZE).len() as f32;
    let content_height = line_count * BODY_FONT_SIZE + SCROLL_ESTIMATE_BOTTOM_PADDING;
    (content_height - viewport_height).max(0.0)
}

fn ensure_editor_caret_visible(editor: &mut EditorState, width: f32, viewport_height: f32) {
    let lines = estimate_wrapped_lines(&editor.text, width, BODY_FONT_SIZE);
    let content_height = lines.len() as f32 * BODY_FONT_SIZE + SCROLL_ESTIMATE_BOTTOM_PADDING;
    let max_scroll = (content_height - viewport_height).max(0.0);
    editor.scroll_y = editor.scroll_y.clamp(0.0, max_scroll);

    let line_index = visual_line_for_byte(&lines, editor.cursor).unwrap_or(0) as f32;
    let caret_top = line_index * BODY_FONT_SIZE;
    let caret_bottom = caret_top + BODY_FONT_SIZE;
    let margin = 2.0;

    if caret_top < editor.scroll_y + margin {
        editor.scroll_y = caret_top - margin;
    } else if caret_bottom > editor.scroll_y + viewport_height - margin {
        editor.scroll_y = caret_bottom - viewport_height + margin;
    }
    editor.scroll_y = editor.scroll_y.clamp(0.0, max_scroll);
}

fn visual_line_for_byte(lines: &[(usize, usize)], byte_index: usize) -> Option<usize> {
    let mut empty_line_at_cursor = None;
    for (index, (start, end)) in lines.iter().enumerate() {
        if byte_index >= *start && byte_index < *end {
            return Some(index);
        }
        if start == end && byte_index == *start {
            empty_line_at_cursor = Some(index);
        }
    }

    if let Some(index) = empty_line_at_cursor {
        return Some(index);
    }
    lines
        .iter()
        .rposition(|(_, end)| byte_index == *end)
        .or_else(|| {
            lines.last().and_then(|(start, end)| {
                (byte_index >= *start && byte_index <= *end).then_some(lines.len() - 1)
            })
        })
}

/// Approximate cosmic-text word wrapping sufficiently closely for scroll
/// bounds, scrollbar size, and caret visibility. The host remains the visual
/// authority; this deliberately includes a small bottom padding so minor font
/// metric differences cannot make the end of a long explanation unreachable.
fn estimate_wrapped_lines(text: &str, width: f32, font_size: f32) -> Vec<(usize, usize)> {
    let available_width = width.max(1.0);
    if text.is_empty() {
        return vec![(0, 0)];
    }

    let mut lines = Vec::new();
    let mut base = 0;
    for part in text.split_inclusive('\n') {
        let content_len = part.len() - usize::from(part.ends_with('\n'));
        wrap_paragraph_estimate(
            text,
            base,
            base + content_len,
            available_width,
            font_size,
            &mut lines,
        );
        base += part.len();
    }
    if text.ends_with('\n') {
        lines.push((text.len(), text.len()));
    }
    lines
}

fn wrap_paragraph_estimate(
    text: &str,
    start: usize,
    end: usize,
    available_width: f32,
    font_size: f32,
    lines: &mut Vec<(usize, usize)>,
) {
    if start == end {
        lines.push((start, end));
        return;
    }

    let mut line_start = start;
    let mut line_width = 0.0;
    for (token_start, token_end, whitespace) in paragraph_tokens(text, start, end) {
        let token_width = estimated_text_width(&text[token_start..token_end], font_size);

        if whitespace {
            // Whitespace at a wrap point is mostly invisible. Keeping it in the
            // current line is closer to cosmic-text than allowing it to create
            // additional visual lines by itself.
            line_width += token_width;
            continue;
        }

        if token_width > available_width {
            if line_width > 0.0 {
                lines.push((line_start, token_start));
            }

            let mut chunk_start = token_start;
            let mut chunk_width = 0.0;
            for (relative, ch) in text[token_start..token_end].char_indices() {
                let byte_index = token_start + relative;
                let char_width = estimated_char_width(ch, font_size);
                if chunk_width > 0.0 && chunk_width + char_width > available_width {
                    lines.push((chunk_start, byte_index));
                    chunk_start = byte_index;
                    chunk_width = char_width;
                } else {
                    chunk_width += char_width;
                }
            }
            line_start = chunk_start;
            line_width = chunk_width;
            continue;
        }

        if line_width > 0.0 && line_width + token_width > available_width {
            lines.push((line_start, token_start));
            line_start = token_start;
            line_width = token_width;
        } else {
            line_width += token_width;
        }
    }
    lines.push((line_start, end));
}

fn paragraph_tokens(text: &str, start: usize, end: usize) -> Vec<(usize, usize, bool)> {
    let mut tokens = Vec::new();
    let mut position = start;
    while position < end {
        let token_start = position;
        let first = text[position..end].chars().next().unwrap();
        let whitespace = first.is_whitespace();
        position += first.len_utf8();
        while position < end {
            let ch = text[position..end].chars().next().unwrap();
            if ch.is_whitespace() != whitespace {
                break;
            }
            position += ch.len_utf8();
        }
        tokens.push((token_start, position, whitespace));
    }
    tokens
}

fn estimated_text_width(text: &str, font_size: f32) -> f32 {
    text.chars()
        .map(|ch| estimated_char_width(ch, font_size))
        .sum()
}

fn estimated_char_width(ch: char, font_size: f32) -> f32 {
    let units = match ch {
        ' ' => 0.25,
        '\t' => 1.0,
        'i' | 'l' | 'j' | 'I' | '!' | '\'' | '`' | '|' | '.' | ',' | ':' | ';' => 0.29,
        'f' | 'r' | 't' | '-' | '[' | ']' | '(' | ')' | '{' | '}' => 0.39,
        'm' | 'w' => 0.82,
        'M' | 'W' => 0.95,
        'A'..='Z' => 0.68,
        '0'..='9' => 0.52,
        'a'..='z' => 0.52,
        '_' | '=' | '+' | '<' | '>' | '#' | '%' | '&' | '@' => 0.62,
        ch if ch.is_ascii_punctuation() => 0.42,
        ch if ch.is_alphabetic() && ch.len_utf8() == 2 => 0.55,
        ch if ch.is_alphabetic() => 0.9,
        ch if ch.is_numeric() => 0.6,
        _ => 1.0,
    };
    units * font_size
}

fn build_overlays(state: &RuntimeState) -> (Vec<OverlayCommand>, Vec<OverlayCommand>) {
    let mut content = Vec::new();

    if state.dots.visible {
        let center_x = dot_center_x(state.viewport_width);
        for time_ns in state.dots.dots.keys() {
            if content.len() >= DOT_COMMAND_BUDGET {
                break;
            }
            let center_y = dot_y(state, *time_ns);
            if center_y < -DOT_DIAMETER || center_y > state.keyboard_top + DOT_DIAMETER {
                continue;
            }
            let rect = RectF {
                x: center_x - DOT_DIAMETER / 2.0,
                y: center_y - DOT_DIAMETER / 2.0,
                w: DOT_DIAMETER,
                h: DOT_DIAMETER,
            };
            push_rect(&mut content, rect, [55, 105, 220, 235], DOT_DIAMETER / 2.0);
            push_rect(
                &mut content,
                RectF {
                    x: rect.x + 1.5,
                    y: rect.y + 1.5,
                    w: rect.w - 3.0,
                    h: rect.h - 3.0,
                },
                [22, 34, 66, 255],
                DOT_DIAMETER / 2.0,
            );
            push_text(
                &mut content,
                rect,
                "i",
                10.0,
                [255, 255, 255, 250],
                OverlayAlign::Center,
                OverlayAlign::Center,
                false,
            );
        }
    }

    let mut ui = Vec::new();
    append_ui_overlay(state, &mut ui);
    (content, ui)
}

fn append_ui_overlay(state: &RuntimeState, commands: &mut Vec<OverlayCommand>) {
    if state.menu_open {
        append_menu_overlay(state, commands);
    }
    if let Some(popup) = &state.popup {
        append_popup_overlay(state, popup, commands);
    }
    if let Some(preview) = &state.import_preview {
        append_import_overlay(state, preview, commands);
    }
}

fn append_menu_overlay(state: &RuntimeState, commands: &mut Vec<OverlayCommand>) {
    let menu = menu_rect(state.viewport_width);
    push_rect(commands, menu, [22, 21, 28, 245], 8.0);

    let rows = [
        "Create explanation dots".to_string(),
        "Show explanation dots".to_string(),
        "Import explanation dots...".to_string(),
        "Export explanation dots...".to_string(),
    ];

    for (index, text) in rows.iter().enumerate() {
        let row = menu_row_rect(menu, index);
        if index < 2 {
            push_rect(commands, row, [35, 34, 43, 180], 5.0);
            let active = if index == 0 {
                state.creation_active
            } else {
                state.dots.visible
            };
            append_toggle(commands, row, active);
        }
        if index == 2 {
            commands.push(OverlayCommand::Rect {
                x: menu.x + 8.0,
                y: row.y - 4.0,
                width: menu.w - 16.0,
                height: 1.0,
                color: [95, 95, 105, 160],
                corner_radius: 0.0,
            });
        }
        push_text(
            commands,
            RectF {
                x: row.x + 8.0,
                y: row.y,
                w: if index < 2 {
                    row.w - 58.0
                } else {
                    row.w - 16.0
                },
                h: row.h,
            },
            text,
            14.0,
            [245, 245, 248, 240],
            OverlayAlign::Start,
            OverlayAlign::Center,
            false,
        );
    }
}

fn append_toggle(commands: &mut Vec<OverlayCommand>, row: RectF, active: bool) {
    let toggle = RectF {
        x: row.x + row.w - 43.0,
        y: row.y + 7.0,
        w: 34.0,
        h: 16.0,
    };
    push_rect(
        commands,
        toggle,
        if active {
            [45, 155, 88, 245]
        } else {
            [145, 62, 68, 225]
        },
        8.0,
    );
    push_rect(
        commands,
        RectF {
            x: if active {
                toggle.x + 20.0
            } else {
                toggle.x + 2.0
            },
            y: toggle.y + 2.0,
            w: 12.0,
            h: 12.0,
        },
        [245, 245, 248, 245],
        6.0,
    );
}

fn append_popup_overlay(
    state: &RuntimeState,
    popup: &PopupState,
    commands: &mut Vec<OverlayCommand>,
) {
    let editor = matches!(popup.mode, PopupMode::Editor(_));
    let layout = popup_layout(
        popup.anchor_x,
        popup.anchor_y,
        state.viewport_width,
        state.keyboard_top,
        editor,
    );
    push_rect(commands, layout.panel, [23, 22, 29, 248], 9.0);
    push_rect(commands, layout.text_rect, [31, 30, 38, 235], 6.0);

    match &popup.mode {
        PopupMode::Viewer(viewer) => {
            append_viewer_overlay(state, popup, &layout, viewer, commands);
        }
        PopupMode::Editor(editor) => {
            append_editor_overlay(popup, editor, &layout, commands);
        }
    }
}

fn append_viewer_overlay(
    state: &RuntimeState,
    popup: &PopupState,
    layout: &PopupLayout,
    viewer: &ViewerState,
    commands: &mut Vec<OverlayCommand>,
) {
    let confirm_delete = viewer.confirm_delete;
    let scroll_y = viewer.scroll_y;
    push_text(
        commands,
        RectF {
            x: layout.panel.x + 14.0,
            y: layout.panel.y + 8.0,
            w: layout.panel.w - 28.0,
            h: 24.0,
        },
        &format!("Explanation at {}", format_timestamp(popup.time_ns)),
        16.0,
        [255, 255, 255, 250],
        OverlayAlign::Start,
        OverlayAlign::Center,
        false,
    );

    if confirm_delete {
        push_text(
            commands,
            inset_rect(layout.text_rect, 10.0),
            "Delete this explanation dot? This cannot be undone.",
            15.0,
            [255, 210, 210, 250],
            OverlayAlign::Start,
            OverlayAlign::Center,
            true,
        );
        push_button(
            commands,
            layout.secondary_button,
            "Cancel",
            [70, 68, 78, 240],
        );
        push_button(
            commands,
            layout.primary_button,
            "Delete",
            [165, 62, 62, 245],
        );
        return;
    }

    let text = state
        .dots
        .dots
        .get(&popup.time_ns)
        .cloned()
        .unwrap_or_else(|| "This explanation dot no longer exists.".into());
    let text_rect = popup_text_rect(layout);
    push_scrolled_text(
        commands,
        text_rect,
        &text,
        BODY_FONT_SIZE,
        [238, 238, 244, 245],
        OverlayAlign::Start,
        OverlayAlign::Start,
        true,
        scroll_y,
        viewer_overlay_selection(viewer),
        None,
        Some("viewer-body"),
    );
    append_scrollbar(commands, layout.text_rect, text_rect, &text, scroll_y);

    push_button(commands, layout.edit_button, "Edit", [55, 105, 190, 240]);
    push_button(
        commands,
        layout.secondary_button,
        "Close",
        [70, 68, 78, 240],
    );
    push_button(
        commands,
        layout.primary_button,
        "Delete",
        [135, 58, 62, 235],
    );
}

fn append_editor_overlay(
    popup: &PopupState,
    editor: &EditorState,
    layout: &PopupLayout,
    commands: &mut Vec<OverlayCommand>,
) {
    push_text(
        commands,
        RectF {
            x: layout.panel.x + 14.0,
            y: layout.panel.y + 8.0,
            w: layout.panel.w - 28.0,
            h: 24.0,
        },
        &format!(
            "{} explanation at {}",
            if editor.draft { "New" } else { "Edit" },
            format_timestamp(popup.time_ns)
        ),
        16.0,
        [255, 255, 255, 250],
        OverlayAlign::Start,
        OverlayAlign::Center,
        false,
    );

    let text_rect = popup_text_rect(layout);
    push_scrolled_text(
        commands,
        text_rect,
        &editor.text,
        BODY_FONT_SIZE,
        [238, 238, 244, 245],
        OverlayAlign::Start,
        OverlayAlign::Start,
        true,
        editor.scroll_y,
        editor_overlay_selection(editor),
        Some(OverlayCaret {
            byte_index: editor.cursor,
            color: [125, 180, 255, 255],
            follow: editor.follow_caret,
        }),
        Some("editor-body"),
    );
    append_scrollbar(
        commands,
        layout.text_rect,
        text_rect,
        &editor.text,
        editor.scroll_y,
    );

    let status = editor.error.clone().unwrap_or_else(|| {
        format!(
            "{}/{} characters",
            editor.text.chars().count(),
            MAX_TEXT_CHARS
        )
    });
    push_text(
        commands,
        RectF {
            x: layout.panel.x + 14.0,
            y: layout.primary_button.y - 23.0,
            w: layout.panel.w - 28.0,
            h: 18.0,
        },
        &status,
        12.5,
        if editor.error.is_some() {
            [255, 145, 145, 245]
        } else {
            [175, 175, 185, 220]
        },
        OverlayAlign::Start,
        OverlayAlign::Center,
        false,
    );

    push_button(
        commands,
        layout.secondary_button,
        "Cancel",
        [70, 68, 78, 240],
    );
    push_button(commands, layout.primary_button, "Save", [45, 135, 82, 245]);
}

fn append_import_overlay(
    state: &RuntimeState,
    preview: &ImportPreview,
    commands: &mut Vec<OverlayCommand>,
) {
    let layout = import_dialog_layout(
        state.viewport_width,
        state.keyboard_top,
        !preview.hash_matches,
    );
    push_rect(commands, layout.panel, [25, 24, 32, 250], 9.0);

    let source = preview
        .source_song_name
        .as_deref()
        .unwrap_or("unknown song");
    let mut lines = vec![
        "Replace all explanation dots for this song?".to_string(),
        format!(
            "{} dots will be imported from {}.",
            preview.total_entries, source
        ),
        "The current visibility preference will be kept.".to_string(),
    ];
    if !preview.hash_matches {
        lines.push("Warning: this file appears to belong to a different MIDI file.".into());
    }

    for (index, line) in lines.iter().enumerate() {
        push_text(
            commands,
            RectF {
                x: layout.panel.x + 16.0,
                y: layout.panel.y + 10.0 + index as f32 * 27.0,
                w: layout.panel.w - 32.0,
                h: 26.0,
            },
            line,
            if index == 0 { 16.0 } else { 13.5 },
            if index == 0 {
                [255, 255, 255, 250]
            } else if index == 3 {
                [255, 190, 95, 250]
            } else {
                [220, 220, 228, 240]
            },
            OverlayAlign::Start,
            OverlayAlign::Center,
            true,
        );
    }

    push_button(commands, layout.cancel_button, "Cancel", [70, 68, 78, 240]);
    push_button(commands, layout.import_button, "Import", [165, 62, 62, 245]);
}

fn popup_text_rect(layout: &PopupLayout) -> RectF {
    let mut rect = inset_rect(layout.text_rect, TEXT_INSET);
    // Keep a consistent gutter for the scrollbar. Reserving it even for short
    // text avoids a circular dependency where wrapping changes when scrolling
    // becomes necessary.
    rect.w = (rect.w - SCROLLBAR_RESERVE).max(1.0);
    rect
}

fn append_scrollbar(
    commands: &mut Vec<OverlayCommand>,
    outer_rect: RectF,
    text_rect: RectF,
    text: &str,
    scroll_y: f32,
) {
    let line_count = estimate_wrapped_lines(text, text_rect.w, BODY_FONT_SIZE).len() as f32;
    let content_height = line_count * BODY_FONT_SIZE + SCROLL_ESTIMATE_BOTTOM_PADDING;
    let viewport_height = text_rect.h;
    let max_scroll = (content_height - viewport_height).max(0.0);
    if max_scroll <= 0.5 {
        return;
    }

    let track = RectF {
        x: outer_rect.x + outer_rect.w - 8.0,
        y: outer_rect.y + 8.0,
        w: SCROLLBAR_WIDTH,
        h: (outer_rect.h - 16.0).max(1.0),
    };
    push_rect(commands, track, [15, 15, 20, 150], 2.0);

    let visible_ratio = (viewport_height / content_height.max(1.0)).clamp(0.0, 1.0);
    let thumb_height = (track.h * visible_ratio).clamp(14.0, track.h);
    let travel = (track.h - thumb_height).max(0.0);
    let progress = if max_scroll > 0.0 {
        (scroll_y / max_scroll).clamp(0.0, 1.0)
    } else {
        0.0
    };
    push_rect(
        commands,
        RectF {
            x: track.x,
            y: track.y + travel * progress,
            w: track.w,
            h: thumb_height,
        },
        [125, 150, 205, 220],
        2.0,
    );
}

fn push_rect(commands: &mut Vec<OverlayCommand>, rect: RectF, color: [u8; 4], radius: f32) {
    commands.push(OverlayCommand::Rect {
        x: rect.x,
        y: rect.y,
        width: rect.w,
        height: rect.h,
        color,
        corner_radius: radius,
    });
}

#[allow(clippy::too_many_arguments)]
fn push_text(
    commands: &mut Vec<OverlayCommand>,
    rect: RectF,
    text: &str,
    font_size: f32,
    color: [u8; 4],
    horizontal_align: OverlayAlign,
    vertical_align: OverlayAlign,
    wrap: bool,
) {
    push_scrolled_text(
        commands,
        rect,
        text,
        font_size,
        color,
        horizontal_align,
        vertical_align,
        wrap,
        0.0,
        None,
        None,
        None,
    );
}

#[allow(clippy::too_many_arguments)]
fn push_scrolled_text(
    commands: &mut Vec<OverlayCommand>,
    rect: RectF,
    text: &str,
    font_size: f32,
    color: [u8; 4],
    horizontal_align: OverlayAlign,
    vertical_align: OverlayAlign,
    wrap: bool,
    scroll_y: f32,
    selection: Option<OverlaySelection>,
    caret: Option<OverlayCaret>,
    text_id: Option<&str>,
) {
    commands.push(OverlayCommand::Text {
        x: rect.x,
        y: rect.y,
        width: rect.w,
        height: rect.h,
        text: text.into(),
        font_size,
        color,
        horizontal_align,
        vertical_align,
        wrap,
        scroll_y,
        selection,
        caret,
        text_id: text_id.map(str::to_string),
    });
}

fn push_button(commands: &mut Vec<OverlayCommand>, rect: RectF, label: &str, color: [u8; 4]) {
    push_rect(commands, rect, color, 5.0);
    push_text(
        commands,
        rect,
        label,
        14.0,
        [255, 255, 255, 245],
        OverlayAlign::Center,
        OverlayAlign::Center,
        false,
    );
}

fn inset_rect(rect: RectF, inset: f32) -> RectF {
    RectF {
        x: rect.x + inset,
        y: rect.y + inset,
        w: (rect.w - inset * 2.0).max(1.0),
        h: (rect.h - inset * 2.0).max(1.0),
    }
}

fn format_timestamp(time_ns: u64) -> String {
    let total_ms = time_ns / 1_000_000;
    let minutes = total_ms / 60_000;
    let seconds = (total_ms / 1000) % 60;
    let millis = total_ms % 1000;
    format!("{minutes}:{seconds:02}.{millis:03}")
}

fn menu_rect(viewport_width: f32) -> RectF {
    let width = MENU_W.min((viewport_width - 16.0).max(120.0));
    RectF {
        x: (viewport_width - width - 10.0).max(8.0),
        y: 78.0,
        w: width,
        h: MENU_ROW_H * 4.0 + 14.0,
    }
}

fn menu_row_rect(menu: RectF, row: usize) -> RectF {
    RectF {
        x: menu.x + 5.0,
        y: menu.y + 7.0 + row as f32 * MENU_ROW_H,
        w: menu.w - 10.0,
        h: MENU_ROW_H,
    }
}

fn menu_row_at(menu: RectF, x: f32, y: f32) -> Option<usize> {
    (0..4).find(|row| menu_row_rect(menu, *row).contains(x, y))
}

struct PopupLayout {
    panel: RectF,
    text_rect: RectF,
    edit_button: RectF,
    secondary_button: RectF,
    primary_button: RectF,
}

fn popup_layout(
    anchor_x: f32,
    anchor_y: f32,
    viewport_width: f32,
    keyboard_top: f32,
    editor: bool,
) -> PopupLayout {
    let width = POPUP_W.min((viewport_width - 16.0).max(180.0));
    let height = if editor { EDITOR_H } else { VIEWER_H }.min((keyboard_top - 86.0).max(180.0));

    let mut x = anchor_x + 14.0;
    if x + width > viewport_width - 8.0 {
        x = anchor_x - width - 14.0;
    }
    x = x.clamp(8.0, (viewport_width - width - 8.0).max(8.0));

    let max_y = (keyboard_top - height - 6.0).max(78.0);
    let y = (anchor_y - height / 2.0).clamp(78.0, max_y);
    let panel = RectF {
        x,
        y,
        w: width,
        h: height,
    };

    let button_h = 30.0;
    let button_w = 72.0;
    let button_y = y + height - button_h - 10.0;
    let primary_button = RectF {
        x: x + width - button_w - 12.0,
        y: button_y,
        w: button_w,
        h: button_h,
    };
    let secondary_button = RectF {
        x: primary_button.x - button_w - 8.0,
        y: button_y,
        w: button_w,
        h: button_h,
    };
    let edit_button = RectF {
        x: secondary_button.x - button_w - 8.0,
        y: button_y,
        w: button_w,
        h: button_h,
    };
    let text_rect = RectF {
        x: x + 10.0,
        y: y + 38.0,
        w: width - 20.0,
        h: (button_y - y - 66.0).max(50.0),
    };

    PopupLayout {
        panel,
        text_rect,
        edit_button,
        secondary_button,
        primary_button,
    }
}

struct ImportDialogLayout {
    panel: RectF,
    import_button: RectF,
    cancel_button: RectF,
}

fn import_dialog_layout(
    viewport_width: f32,
    keyboard_top: f32,
    mismatch: bool,
) -> ImportDialogLayout {
    let width = 450.0_f32.min((viewport_width - 16.0).max(180.0));
    let height = if mismatch { 174.0 } else { 146.0 };
    let x = ((viewport_width - width) / 2.0).max(8.0);
    let desired_y = ((keyboard_top - height) / 2.0).max(82.0);
    let max_y = (keyboard_top - height - 6.0).max(82.0);
    let y = desired_y.min(max_y);
    let panel = RectF {
        x,
        y,
        w: width,
        h: height,
    };

    let button_w = 88.0;
    let button_h = 30.0;
    let button_y = y + height - button_h - 10.0;
    let import_button = RectF {
        x: x + width - button_w - 14.0,
        y: button_y,
        w: button_w,
        h: button_h,
    };
    let cancel_button = RectF {
        x: import_button.x - button_w - 8.0,
        y: button_y,
        w: button_w,
        h: button_h,
    };

    ImportDialogLayout {
        panel,
        import_button,
        cancel_button,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_editor(text: &str, cursor: usize, scroll_y: f32) -> EditorState {
        EditorState {
            draft: true,
            text: text.into(),
            cursor,
            selection_anchor: None,
            mouse_selecting: false,
            paste_pending: false,
            error: None,
            scroll_y,
            follow_caret: true,
        }
    }

    #[test]
    fn export_file_name_is_a_safe_basename() {
        assert_eq!(export_file_name("song.mid"), "song.explanation-dots.json");
        assert_eq!(export_file_name("song"), "song.explanation-dots.json");
        assert_eq!(export_file_name("a/b.mid"), "a_b.explanation-dots.json");
    }

    #[test]
    fn editor_editing_is_unicode_safe() {
        let mut editor = test_editor("aé🎵", 0, 0.0);
        editor.cursor = next_char_boundary(&editor.text, 0);
        assert_eq!(editor.cursor, 1);
        editor.cursor = next_char_boundary(&editor.text, editor.cursor);
        assert_eq!(editor.cursor, 3);
        insert_editor_text(&mut editor, "x");
        assert_eq!(editor.text, "aéx🎵");
        editor_backspace(&mut editor);
        assert_eq!(editor.text, "aé🎵");
        editor.cursor = editor.text.len();
        editor_backspace(&mut editor);
        assert_eq!(editor.text, "aé");
    }

    #[test]
    fn editor_uses_host_caret_without_altering_source_text() {
        let popup = PopupState {
            time_ns: 0,
            anchor_x: 100.0,
            anchor_y: 100.0,
            mode: PopupMode::Editor(test_editor("ab", 1, 0.0)),
        };
        let PopupMode::Editor(editor) = &popup.mode else {
            unreachable!();
        };
        let layout = popup_layout(100.0, 100.0, 800.0, 600.0, true);
        let mut commands = Vec::new();
        append_editor_overlay(&popup, editor, &layout, &mut commands);

        assert!(commands.iter().any(|command| matches!(
            command,
            OverlayCommand::Text {
                text,
                caret:
                    Some(OverlayCaret {
                        byte_index: 1, ..
                    }),
                ..
            } if text == "ab"
        )));
        assert!(commands.iter().all(|command| !matches!(
            command,
            OverlayCommand::Text { text, .. } if text.contains('▏')
        )));
    }

    #[test]
    fn long_text_scrolling_is_clamped_but_reaches_the_end() {
        let text = "the quick brown fox jumps over the lazy dog ".repeat(30);
        let max_scroll = estimated_max_scroll(&text, 200.0, 100.0);
        assert!(max_scroll > 100.0);

        assert_eq!(adjusted_scroll(0.0, 30.0, &text, 200.0, 100.0), 0.0);
        assert_eq!(
            adjusted_scroll(max_scroll, -5000.0, &text, 200.0, 100.0),
            max_scroll
        );
        let midway = adjusted_scroll(0.0, -60.0, &text, 200.0, 100.0);
        assert!(midway > 0.0);
    }

    #[test]
    fn editor_caret_is_scrolled_into_view() {
        let text = "This is a long multiline explanation with enough words to wrap. ".repeat(20);
        let mut editor = test_editor(&text, text.len(), 0.0);
        editor.draft = false;
        ensure_editor_caret_visible(&mut editor, 200.0, 100.0);
        assert!(editor.scroll_y > 0.0);

        let lines = estimate_wrapped_lines(&editor.text, 200.0, BODY_FONT_SIZE);
        let line = visual_line_for_byte(&lines, editor.cursor).unwrap() as f32;
        let caret_top = line * BODY_FONT_SIZE;
        let caret_bottom = caret_top + BODY_FONT_SIZE;
        assert!(caret_top >= editor.scroll_y - 0.1);
        assert!(caret_bottom <= editor.scroll_y + 100.0 + 0.1);
    }

    #[test]
    fn vertical_cursor_movement_is_unicode_safe() {
        let mut editor = test_editor("ab cd\né🎵xy\nlast", 2, 0.0);
        editor.draft = false;
        move_editor_cursor_vertical(&mut editor, 1000.0, true, false);
        let line_start = "ab cd\n".len();
        assert_eq!(editor.text[line_start..editor.cursor].chars().count(), 2);
        move_editor_cursor_vertical(&mut editor, 1000.0, true, false);
        let last_start = "ab cd\né🎵xy\n".len();
        assert_eq!(editor.text[last_start..editor.cursor].chars().count(), 2);
        move_editor_cursor_vertical(&mut editor, 1000.0, false, false);
        assert!(editor.cursor <= editor.text.len());
    }

    #[test]
    fn editor_overlay_carries_scroll_offset_to_host() {
        let long_text = "scrollable explanation text ".repeat(30);
        let popup = PopupState {
            time_ns: 0,
            anchor_x: 100.0,
            anchor_y: 100.0,
            mode: PopupMode::Editor(test_editor(&long_text, 0, 25.0)),
        };
        let PopupMode::Editor(editor) = &popup.mode else {
            unreachable!();
        };
        let layout = popup_layout(100.0, 100.0, 800.0, 600.0, true);
        let mut commands = Vec::new();
        append_editor_overlay(&popup, editor, &layout, &mut commands);

        assert!(commands.iter().any(|command| matches!(
            command,
            OverlayCommand::Text {
                text,
                scroll_y,
                ..
            } if text == &long_text && (*scroll_y - 25.0).abs() < f32::EPSILON
        )));
    }

    #[test]
    fn selection_replacement_and_deletion_are_unicode_safe() {
        let mut editor = test_editor("aé🎵 tail", 3, 0.0);
        editor.selection_anchor = Some(1);
        assert_eq!(editor_selection_range(&editor), Some((1, 3)));
        assert_eq!(selected_editor_text(&editor).as_deref(), Some("é"));

        insert_editor_text(&mut editor, "X");
        assert_eq!(editor.text, "aX🎵 tail");
        assert_eq!(editor.cursor, 2);
        assert_eq!(editor_selection_range(&editor), None);

        editor.selection_anchor = Some(2);
        editor.cursor = 6;
        assert!(delete_editor_selection(&mut editor));
        assert_eq!(editor.text, "aX tail");
        assert_eq!(editor.cursor, 2);
    }

    #[test]
    fn shift_cursor_movement_extends_and_plain_movement_collapses_selection() {
        let mut editor = test_editor("abcdef", 2, 0.0);
        set_editor_cursor(&mut editor, 5, true);
        assert_eq!(editor_selection_range(&editor), Some((2, 5)));
        set_editor_cursor(&mut editor, 1, true);
        assert_eq!(editor_selection_range(&editor), Some((1, 2)));

        editor.selection_anchor = Some(2);
        editor.cursor = 5;
        let collapsed = editor_selection_range(&editor).map(|(start, _)| start);
        assert_eq!(collapsed, Some(2));
    }

    #[test]
    fn paste_replaces_selection_and_normalizes_control_characters() {
        let mut editor = test_editor("hello world", "hello world".len(), 0.0);
        editor.selection_anchor = Some(6);
        insert_editor_text(&mut editor, "there\r\nfriend\u{7}");
        assert_eq!(editor.text, "hello there\nfriend");
        assert_eq!(editor.cursor, "hello there\nfriend".len());
    }

    #[test]
    fn editor_overlay_carries_exact_selection_and_interaction_metadata() {
        let mut editor = test_editor("abcdef", 5, 0.0);
        editor.selection_anchor = Some(1);
        let popup = PopupState {
            time_ns: 0,
            anchor_x: 100.0,
            anchor_y: 100.0,
            mode: PopupMode::Editor(editor),
        };
        let PopupMode::Editor(editor) = &popup.mode else {
            unreachable!();
        };
        let layout = popup_layout(100.0, 100.0, 800.0, 600.0, true);
        let mut commands = Vec::new();
        append_editor_overlay(&popup, editor, &layout, &mut commands);

        assert!(commands.iter().any(|command| matches!(
            command,
            OverlayCommand::Text {
                selection:
                    Some(OverlaySelection {
                        start: 1,
                        end: 5,
                        ..
                    }),
                caret:
                    Some(OverlayCaret {
                        byte_index: 5,
                        follow: true,
                        ..
                    }),
                text_id: Some(text_id),
                ..
            } if text_id == "editor-body"
        )));
    }

    #[test]
    fn popup_stays_inside_viewport() {
        let layout = popup_layout(790.0, 90.0, 800.0, 600.0, false);
        assert!(layout.panel.x >= 8.0);
        assert!(layout.panel.x + layout.panel.w <= 800.0);
        assert!(layout.panel.y >= 78.0);
        assert!(layout.panel.y + layout.panel.h <= 600.0);
    }

    #[test]
    fn timestamp_format_is_compact() {
        assert_eq!(format_timestamp(61_250_000_000), "1:01.250");
    }
}
