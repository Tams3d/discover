use gpui_kit::component::ActiveTheme;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyWindowHandle, App, Entity, IntoElement, KeyDownEvent, Render, ScrollHandle, Task, Window,
    div, px, size,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::AppError;
use crate::index::{self, Index, Snapshot};
use crate::layout::{RESULT_HEIGHT, ROW_HEIGHT, VISIBLE_RESULTS, WINDOW_WIDTH};
use crate::providers::apps::AppProvider;
use crate::providers::frecency::FrecencyStore;
use crate::providers::{Action, CancelToken, Item, ItemId, Provider, Query};
use crate::search;
use crate::ui::results::render_results;

/// Search bar view for the launcher window
pub struct Launcher {
    input: Entity<InputState>,
    index: Arc<Index>,
    index_generation: u64,
    apps: Arc<AppProvider>,
    frecency: Arc<FrecencyStore>,
    results: Vec<Item>,
    selected: usize,
    /// Short-lived message shown above the results (open errors, copy feedback)
    status: Option<String>,
    /// Debounce plus search pipeline; replacing it cancels the old one
    search_task: Option<Task<()>>,
    /// Last height applied to the window, so redundant resizes are skipped
    last_window_height: f32,
    visible: bool,
    scroll_handle: ScrollHandle,
    search_generation: Arc<AtomicU64>,
    window_handle: AnyWindowHandle,
    config: crate::config::Shared,
    /// Rules hash of the last applied configuration
    last_rules_hash: u64,
}

impl std::fmt::Debug for Launcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Launcher")
            .field("visible", &self.visible)
            .field("results", &self.results.len())
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl Launcher {
    pub fn new(window: &mut Window, cx: &mut Context<Self>, config: crate::config::Shared) -> Self {
        let last_rules_hash = config.load().settings_hash();
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search apps and files..."));
        input.update(cx, |state, cx| state.focus(window, cx));

        // Closing the window only hides it: Discover keeps running in the
        // background so the global hotkey always works
        let entity = cx.entity();
        window.on_window_should_close(cx, move |window, cx| {
            entity.update(cx, |launcher, _| launcher.visible = false);
            #[cfg(target_os = "windows")]
            crate::app::hide_window(window);
            #[cfg(not(target_os = "windows"))]
            {
                let _ = window;
                cx.hide();
            }
            false
        });

        let index = Arc::new(Index::new());
        index::spawn_indexer(Arc::clone(&index), Arc::clone(&config));

        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.focus_input(window, cx);
            } else {
                // Losing focus hides the launcher, like Raycast
                this.hide(window);
            }
        })
        .detach();

        cx.subscribe(&input, |this, _input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.on_query_change(cx);
            }
        })
        .detach();
        // One ping per index change; no timer polls the index
        let index_updates = index.subscribe();
        cx.spawn(async move |this, cx| {
            while index_updates.recv().await.is_ok() {
                let Some(this) = this.upgrade() else {
                    break;
                };
                this.update(cx, |this, cx| {
                    this.index_generation = this.index.generation();
                    this.schedule_search(cx);
                });
            }
        })
        .detach();

        let apps = Arc::new(AppProvider::default());
        let frecency = Arc::new(FrecencyStore::default());
        Self::reload_sources(cx);

        Self {
            input,
            index,
            index_generation: 0,
            apps,
            frecency,
            results: Vec::new(),
            selected: 0,
            status: None,
            search_task: None,
            last_window_height: ROW_HEIGHT,
            visible: false,
            scroll_handle: ScrollHandle::new(),
            search_generation: Arc::new(AtomicU64::new(0)),
            window_handle: window.window_handle(),
            config,
            last_rules_hash,
        }
    }

    /// Applies a reloaded configuration to the running launcher
    pub(crate) fn on_config_changed(&mut self, cx: &mut Context<Self>) {
        let hash = self.config.load().settings_hash();
        if hash != self.last_rules_hash {
            self.last_rules_hash = hash;
            self.index.request_rescan();
        }
        self.schedule_search(cx);
    }

    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    pub fn toggle_visible(&mut self) -> bool {
        self.visible = !self.visible;
        self.visible
    }

    pub(crate) fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |state, cx| state.focus(window, cx));
    }

    pub(crate) fn move_selection(&mut self, delta: isize) {
        if self.results.is_empty() {
            self.selected = 0;
            return;
        }
        let len = self.results.len() as isize;
        let next = (self.selected as isize + delta).rem_euclid(len);
        self.selected = next as usize;
        self.scroll_handle.scroll_to_item(self.selected);
    }

    pub(crate) fn select(&mut self, index: usize) {
        if index < self.results.len() {
            self.selected = index;
            self.scroll_handle.scroll_to_item(index);
        }
    }

    pub(crate) fn selected_item(&self) -> Option<&Item> {
        self.results.get(self.selected)
    }

    pub(crate) fn record_launch(&mut self, id: &ItemId) {
        let frecency = Arc::make_mut(&mut self.frecency);
        frecency.record_launch(&id.0);
        frecency.save();
    }

    /// Reloads the app list and launch history off the UI thread
    fn reload_sources(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move { (AppProvider::load(), FrecencyStore::load()) })
                .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.update(cx, |this, cx| {
                this.apps = Arc::new(loaded.0);
                this.frecency = Arc::new(loaded.1);
                this.schedule_search(cx);
            });
        })
        .detach();
    }

    /// Rebuilds the index and refreshes the app list
    pub(crate) fn request_rescan(&self, cx: &mut Context<Self>) {
        self.index.request_rescan();
        Self::reload_sources(cx);
    }

    /// Drops the in-memory launch history after the store was deleted
    pub(crate) fn clear_frecency(&mut self, cx: &mut Context<Self>) {
        self.frecency = Arc::new(FrecencyStore::default());
        self.schedule_search(cx);
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut App) {
        self.select(index);
        let Some(item) = self.selected_item().cloned() else {
            return;
        };
        if let Some(Action::Open(path)) = item
            .actions
            .iter()
            .find(|action| matches!(action, Action::Open(_)))
            && !std::path::Path::new(path).exists()
        {
            self.status = Some(format!("Not found: {path}"));
            cx.refresh_windows();
            return;
        }
        self.record_launch(&item.id);
        open_item(&item, cx);

        self.clear_query(window, cx);
        self.hide(window);
    }

    /// Empties the query and the result list, and shrinks the window back
    fn clear_query(&mut self, window: &mut Window, cx: &mut App) {
        // Cancel any in-flight search so it cannot repaint stale results
        self.search_task = None;
        self.search_generation.fetch_add(1, Ordering::Relaxed);

        self.input.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        self.results.clear();
        self.selected = 0;
        self.status = None;
        if (self.last_window_height - ROW_HEIGHT).abs() > f32::EPSILON {
            self.last_window_height = ROW_HEIGHT;
            window.resize(size(px(WINDOW_WIDTH), px(ROW_HEIGHT)));
        }
    }

    fn copy_selected(&mut self, cx: &mut App) {
        let Some(item) = self.selected_item() else {
            return;
        };
        let Some(Action::CopyText(text)) = item
            .actions
            .iter()
            .find(|action| matches!(action, Action::CopyText(_)))
        else {
            return;
        };
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.clone()));
    }

    fn reveal_selected(&mut self) {
        let Some(item) = self.selected_item() else {
            return;
        };
        if let Some(Action::RevealInFolder(path)) = item
            .actions
            .iter()
            .find(|action| matches!(action, Action::RevealInFolder(_)))
        {
            reveal_in_folder(path);
        }
    }

    fn hide(&mut self, window: &mut Window) {
        self.visible = false;
        #[cfg(target_os = "windows")]
        crate::app::hide_window(window);
        #[cfg(not(target_os = "windows"))]
        let _ = window;
    }

    fn on_query_change(&mut self, cx: &mut Context<Self>) {
        self.status = None;
        self.schedule_search(cx);
    }

    /// Debounces and runs one search; replacing the task cancels the old one
    fn schedule_search(&mut self, cx: &mut Context<Self>) {
        // Dropping the previous task cancels it
        self.search_task = None;

        let query = self.input.read(cx).value().as_ref().trim().to_owned();
        let generation = self.search_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let current = Arc::clone(&self.search_generation);
        let snapshot = self.index.load_full();
        let apps = Arc::clone(&self.apps);
        let frecency = Arc::clone(&self.frecency);
        let window_handle = self.window_handle;
        let search = self.config.load().search.clone();
        let debounce = std::time::Duration::from_millis(search.debounce_ms);
        let limit = search.max_results;

        self.search_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(debounce).await;
            if current.load(Ordering::Relaxed) != generation {
                return;
            }

            let results = if query.is_empty() {
                Vec::new()
            } else {
                cx.background_spawn(async move {
                    compute_results(snapshot, query, apps, frecency, current, generation, limit)
                })
                .await
            };

            let Some(this) = this.upgrade() else {
                return;
            };
            let resize = this.update(cx, |this, cx| {
                if this.search_generation.load(Ordering::Relaxed) == generation {
                    this.set_results(results, cx);
                }
                let height = this.desired_height();
                if (this.last_window_height - height).abs() <= f32::EPSILON {
                    return None;
                }
                this.last_window_height = height;
                Some(height)
            });
            let Some(height) = resize else {
                return;
            };
            if let Err(err) = cx.update_window(window_handle, |_, window, _| {
                window.resize(size(px(WINDOW_WIDTH), px(height)));
            }) {
                tracing::debug!(?err, "launcher window closed before resizing");
            }
        }));
    }

    fn set_results(&mut self, results: Vec<Item>, cx: &mut Context<Self>) {
        self.results = results;
        self.selected = 0;
        self.scroll_handle.scroll_to_item(0);
        cx.notify();
    }

    fn desired_height(&self) -> f32 {
        let rows = self.results.len().min(VISIBLE_RESULTS) + usize::from(self.status.is_some());
        ROW_HEIGHT + rows as f32 * RESULT_HEIGHT
    }
}

/// File search as a provider over the current snapshot
struct FileProvider {
    snapshot: Arc<Snapshot>,
    limit: usize,
    generation: Arc<AtomicU64>,
    expected: u64,
}

impl Provider for FileProvider {
    fn id(&self) -> &'static str {
        "files"
    }

    fn triggers(&self) -> &'static [&'static str] {
        &["f", "/"]
    }

    fn query(&self, q: &Query, _cancel: &CancelToken) -> Vec<Item> {
        search::search_snapshot(
            &self.snapshot,
            &q.text,
            self.limit,
            Some((self.generation.as_ref(), self.expected)),
        )
        .into_iter()
        .filter_map(|id| {
            let row = self.snapshot.row(id)?;
            let path = self
                .snapshot
                .path(id)
                .unwrap_or_else(|| row.name().to_owned());
            Some(file_item(&path, row.name(), row.flags().is_directory()))
        })
        .collect()
    }
}

/// Merges provider hits into one ranked list
fn compute_results(
    snapshot: Arc<Snapshot>,
    query: String,
    apps: Arc<AppProvider>,
    frecency: Arc<FrecencyStore>,
    current: Arc<AtomicU64>,
    generation: u64,
    limit: usize,
) -> Vec<Item> {
    let files = FileProvider {
        snapshot,
        limit,
        generation: Arc::clone(&current),
        expected: generation,
    };
    let providers: [&dyn Provider; 2] = [apps.as_ref(), &files];
    let parsed = Query::parse(query, |token| {
        providers.iter().any(|provider| {
            provider
                .triggers()
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(token))
        })
    });

    let cancel = CancelToken::default();
    let mut items = Vec::new();
    for provider in providers {
        if !provider.accepts(&parsed) {
            continue;
        }
        items.extend(provider.query(&parsed, &cancel));
    }

    for item in &mut items {
        item.score *= frecency.boost(&item.id.0);
    }

    items.sort_by(|a, b| b.score.total_cmp(&a.score));
    // The same path can be reached twice (junctions, overlapping sources)
    let mut seen = std::collections::HashSet::new();
    items.retain(|item| seen.insert(item.id.clone()));
    items.truncate(limit);
    items
}

fn file_item(path: &str, name: &str, is_dir: bool) -> Item {
    Item {
        id: ItemId(format!("file:{path}")),
        title: name.to_owned(),
        subtitle: Some(display_path(path, is_dir).into_owned()),
        score: if is_dir { 8.0 } else { 10.0 },
        actions: vec![
            Action::Open(path.to_owned()),
            Action::RevealInFolder(std::path::PathBuf::from(path)),
            Action::CopyText(path.to_owned()),
        ],
    }
}

/// Marks directories with a trailing separator in the displayed path
fn display_path(path: &str, is_dir: bool) -> std::borrow::Cow<'_, str> {
    if is_dir && !path.ends_with('\\') {
        std::borrow::Cow::Owned(format!("{path}\\"))
    } else {
        std::borrow::Cow::Borrowed(path)
    }
}

fn open_item(item: &Item, cx: &mut App) {
    let Some(action) = item.actions.first() else {
        return;
    };
    dispatch_action(action, cx);
}

fn dispatch_action(action: &Action, cx: &mut App) {
    match action {
        Action::Open(path) => open_path(path),
        Action::RevealInFolder(path) => reveal_in_folder(path),
        Action::CopyText(text) => {
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.clone()));
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn open_path(path: &str) {
    let path = path.to_owned();
    // ShellExecuteW may pump the shell's message loop. Doing that inside a GPUI
    // event handler re-enters the app while it is borrowed, which aborts the
    // process. Hand the call to a worker thread instead
    std::thread::spawn(move || shell_open(&path));
}

#[cfg(target_os = "windows")]
fn shell_open(path: &str) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    // SAFETY: COM is initialised once on this worker thread and balanced below
    let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    if hr < 0 {
        tracing::warn!(hr, "failed to initialize COM before opening a path");
    }

    let op: Vec<u16> = std::ffi::OsStr::new("open")
        .encode_wide()
        .chain(Some(0))
        .collect();
    let path_w: Vec<u16> = std::ffi::OsStr::new(path)
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: all strings are NUL-terminated UTF-16 buffers that outlive the call
    let code = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    } as isize;

    // S_FALSE (1) still requires a matching CoUninitialize
    if hr >= 0 {
        // SAFETY: balances the successful CoInitializeEx above
        unsafe { CoUninitialize() };
    }

    if code > 32 {
        return;
    }

    // Explorer resolves shortcuts natively; the direct shell call can be
    // denied for them (observed for Start Menu .lnk files)
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".lnk") || lower.ends_with(".url") {
        match std::process::Command::new(explorer_path())
            .arg(path)
            .spawn()
        {
            Ok(_) => return,
            Err(err) => tracing::error!(%err, path, "Explorer fallback failed"),
        }
    }
    let err = AppError::Shell(code as i32);
    tracing::error!(%err, path, "failed to open path");
}

/// Absolute Explorer path, never resolved through PATH
#[cfg(target_os = "windows")]
fn explorer_path() -> std::path::PathBuf {
    std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join("explorer.exe")
}

#[cfg(target_os = "windows")]
fn reveal_in_folder(path: &std::path::Path) {
    use std::os::windows::process::CommandExt;

    let arg = format!("/select,\"{}\"", path.display());
    if let Err(err) = std::process::Command::new(explorer_path())
        .raw_arg(arg)
        .spawn()
    {
        tracing::error!(%err, path = %path.display(), "failed to reveal path in Explorer");
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn open_path(_path: &str) {}

#[cfg(not(target_os = "windows"))]
fn reveal_in_folder(_path: &std::path::Path) {}

#[cfg(test)]
#[path = "../tests/launcher.rs"]
mod tests;

impl Render for Launcher {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            // Captured before the focused input sees the key, so arrows and
            // enter drive the selection instead of the text cursor
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let control = event.keystroke.modifiers.control;
                match event.keystroke.key.as_str() {
                    "up" => {
                        this.move_selection(-1);
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "down" => {
                        this.move_selection(1);
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "escape" => {
                        this.hide(window);
                        cx.stop_propagation();
                    }
                    "c" if control && event.keystroke.modifiers.shift => {
                        this.copy_selected(cx);
                        cx.stop_propagation();
                    }
                    "enter" if control => {
                        this.reveal_selected();
                        cx.stop_propagation();
                    }
                    "enter" => {
                        this.activate(this.selected, window, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .h(px(ROW_HEIGHT))
                    .min_h(px(ROW_HEIGHT))
                    .w_full()
                    .flex()
                    .flex_none()
                    .items_center()
                    .px(px(20.))
                    .child(
                        Input::new(&self.input)
                            .appearance(false)
                            .w_full()
                            .h_full()
                            .px(px(0.))
                            .py(px(0.))
                            .text_size(px(20.))
                            .line_height(px(28.))
                            .text_color(theme.foreground),
                    ),
            )
            .children(self.status.clone().map(|status| {
                div()
                    .h(px(RESULT_HEIGHT))
                    .flex_none()
                    .flex()
                    .items_center()
                    .px(px(20.))
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .truncate()
                    .child(status)
            }))
            .child(render_results(
                &self.results,
                self.selected,
                &self.scroll_handle,
                cx,
                |this, index| this.select(index),
                |this, index, window, cx| this.activate(index, window, cx),
            ))
    }
}
