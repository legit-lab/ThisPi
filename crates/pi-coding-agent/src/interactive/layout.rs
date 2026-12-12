//! The component tree of the mode and the renderers it mounts into (upstream `chat-viewport.ts`
//! and `tui-renderer.ts`).

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use pi_tui::components::{
    ScrollFollow, ScrollOverscroll, ScrollViewScrollbar, StackChild, StackEntryOptions, StackOptions,
};
use pi_tui::layout_node::{LayoutNode, StackBasis};
use pi_tui::terminal_image::{
    CapabilityOverrides, ImageProtocol, get_capabilities, is_image_line, set_capability_overrides,
};
use pi_tui::{
    Component, ComponentRef, Container, HStack, MouseResponse, ScrollView, ScrollViewHandle, ScrollViewOptions,
    TerminalRef, Tui, TuiAltScreenOptions, TuiMode as RendererMode, TuiMouseButton, TuiMouseEvent, TuiMouseEventResult,
    TuiMouseEventType, TuiOptions, VStack, WheelScrollLines, component,
};

use super::mode::InteractiveMode;
use super::sidebar::Sidebar;
use crate::interactive_components::key_display_text;
use crate::settings::SettingsManager;
use crate::settings::schema::{FullscreenScrollbar, TuiMode};
use crate::theme::{TerminalTheme, ThemeBg, ThemeColor, ThemeHost, theme};

#[derive(Clone, Copy)]
struct ImageCheckCache {
    full_width: usize,
    chat_width: usize,
    child_count: usize,
    checked_at: Instant,
    has_images: bool,
}

/// The containers of the transcript and the input dock, kept across renderer switches.
pub(super) struct Layout {
    pub header: Rc<RefCell<Container>>,
    pub loaded_resources: Rc<RefCell<Container>>,
    pub chat: Rc<RefCell<Container>>,
    pub document: Rc<RefCell<Container>>,
    pub pending: Rc<RefCell<Container>>,
    pub status: Rc<RefCell<Container>>,
    /// Extension widgets above and below the editor.
    pub widgets_above: Rc<RefCell<Container>>,
    pub editor: Rc<RefCell<Container>>,
    pub widgets_below: Rc<RefCell<Container>>,
    pub footer: Rc<RefCell<Container>>,
    /// Fullscreen layout: a transcript and sidebar above the fixed input dock.
    pub root: ComponentRef,
    pub transcript: ScrollViewHandle,
    sidebar: Rc<RefCell<Sidebar>>,
    sidebar_scroll: ScrollViewHandle,
    sidebar_enabled: Rc<Cell<bool>>,
}

fn shared_container() -> Rc<RefCell<Container>> {
    Rc::new(RefCell::new(Container::new()))
}

fn entry(child: ComponentRef, options: StackEntryOptions) -> StackChild {
    StackChild::Entry(child, options)
}

impl Layout {
    pub fn new(editor: Rc<RefCell<Container>>, settings: &SettingsManager, owner: Weak<InteractiveMode>) -> Self {
        let (header, loaded_resources, chat) = (shared_container(), shared_container(), shared_container());
        let mut document = Container::new();
        document.add_child(header.clone());
        document.add_child(loaded_resources.clone());
        document.add_child(chat.clone());
        let document = Rc::new(RefCell::new(document));
        let (pending, status, footer) = (shared_container(), shared_container(), shared_container());
        let (widgets_above, widgets_below) = (shared_container(), shared_container());
        let transcript = ScrollView::new(
            document.clone(),
            ScrollViewOptions {
                follow: ScrollFollow::End,
                primary: true,
                overscroll: ScrollOverscroll::Chain,
                scrollbar: scrollbar_setting(settings.fullscreen_scrollbar()),
                scrollbar_track_style: Some(Rc::new(|text: &str| theme().fg(ThemeColor::ScrollbarTrack, text))),
                scrollbar_thumb_style: Some(Rc::new(|text: &str| theme().fg(ThemeColor::ScrollbarThumb, text))),
                scrollbar_hide_delay_ms: None,
            },
        );
        let transcript_handle = transcript.handle();
        let sidebar_enabled = Rc::new(Cell::new(true));
        let sidebar_component = Rc::new(RefCell::new(Sidebar::new(owner)));
        let sidebar = ScrollView::new(
            sidebar_component.clone(),
            ScrollViewOptions {
                overscroll: ScrollOverscroll::Contain,
                scrollbar: ScrollViewScrollbar::Auto,
                scrollbar_track_style: Some(Rc::new(|text: &str| theme().fg(ThemeColor::ScrollbarTrack, text))),
                scrollbar_thumb_style: Some(Rc::new(|text: &str| theme().fg(ThemeColor::ScrollbarThumb, text))),
                ..ScrollViewOptions::default()
            },
        );
        let sidebar_scroll = sidebar.handle();
        let can_split = {
            let enabled = sidebar_enabled.clone();
            let transcript = transcript_handle.clone();
            let chat_ref = chat.clone();
            let document: ComponentRef = document.clone();
            let cache: Cell<Option<ImageCheckCache>> = Cell::new(None);
            Rc::new(move |full_width, chat_width| {
                if !enabled.get() {
                    return false;
                }
                if get_capabilities().images.is_none() {
                    cache.set(None);
                    return true;
                }
                let child_count = chat_ref.borrow().children.len();
                let now = Instant::now();
                if let Some(prev) = cache.get()
                    && prev.full_width == full_width
                    && prev.chat_width == chat_width
                    && prev.child_count == child_count
                    && now.duration_since(prev.checked_at) < Duration::from_millis(120)
                {
                    return !prev.has_images;
                }
                let had_images = cache.get().is_some_and(|entry| entry.has_images);
                let has_images = if had_images {
                    transcript_has_images(&document, transcript.get_content_width(full_width))
                        || (full_width != chat_width
                            && transcript_has_images(&document, transcript.get_content_width(chat_width)))
                } else {
                    transcript_has_images(&document, transcript.get_content_width(chat_width))
                };
                cache.set(Some(ImageCheckCache { full_width, chat_width, child_count, checked_at: now, has_images }));
                !has_images
            })
        };
        let workspace = workspace_row(transcript, sidebar, can_split);
        let dock_options =
            |min_size| StackEntryOptions { shrink: Some(1), min_size: Some(min_size), ..Default::default() };
        let dock = VStack::new(
            vec![
                entry(pending.clone(), dock_options(0)),
                entry(status.clone(), dock_options(0)),
                entry(widgets_above.clone(), dock_options(0)),
                entry(editor.clone(), dock_options(3)),
                entry(widgets_below.clone(), dock_options(0)),
                entry(footer.clone(), dock_options(0)),
            ],
            StackOptions::default(),
        );
        let workspace_options = StackEntryOptions {
            basis: Some(StackBasis::Fixed(0)),
            grow: Some(1),
            shrink: Some(1),
            min_size: Some(1),
            ..Default::default()
        };
        let dock_root_options = StackEntryOptions {
            basis: Some(StackBasis::Auto),
            grow: Some(0),
            shrink: Some(1),
            min_size: Some(1),
            ..Default::default()
        };
        let root = VStack::new(
            vec![entry(workspace, workspace_options), entry(component(dock), dock_root_options)],
            StackOptions::default(),
        );
        Self {
            header,
            loaded_resources,
            chat,
            document,
            pending,
            status,
            widgets_above,
            editor,
            widgets_below,
            footer,
            root: component(root),
            transcript: transcript_handle,
            sidebar: sidebar_component,
            sidebar_scroll,
            sidebar_enabled,
        }
    }

    pub fn toggle_sidebar(&self) -> bool {
        let enabled = !self.sidebar_enabled.get();
        self.sidebar_enabled.set(enabled);
        enabled
    }

    pub fn inspect_swarm_overview(&self) {
        self.sidebar.borrow_mut().show_overview();
        self.sidebar_scroll.scroll_to_start();
    }

    pub fn inspect_swarm_member(&self, name: &str) {
        self.sidebar.borrow_mut().inspect_member(name);
        self.sidebar_scroll.scroll_to_start();
        self.sidebar_enabled.set(true);
    }

    pub fn inspect_swarm_board(&self) {
        self.sidebar.borrow_mut().inspect_board();
        self.sidebar_scroll.scroll_to_start();
        self.sidebar_enabled.set(true);
    }

    pub fn inspect_swarm_summary(&self) {
        self.sidebar.borrow_mut().inspect_summary();
        self.sidebar_scroll.scroll_to_start();
        self.sidebar_enabled.set(true);
    }

    pub fn reset_sidebar_scroll(&self) {
        self.sidebar_scroll.scroll_to_start();
    }

    /// The regular renderer's root children, also used to find focus in fullscreen.
    pub fn roots(&self) -> Vec<ComponentRef> {
        vec![
            self.document.clone(),
            self.pending.clone(),
            self.status.clone(),
            self.widgets_above.clone(),
            self.editor.clone(),
            self.widgets_below.clone(),
            self.footer.clone(),
        ]
    }
}

const SIDEBAR_MIN_COLUMNS: usize = 104;
const SIDEBAR_WIDE_COLUMNS: usize = 140;
const SIDEBAR_MIN_ROWS: usize = 18;

type CanSplit = Rc<dyn Fn(usize, usize) -> bool>;

struct WorkspaceRow {
    row: HStack,
    transcript: Rc<RefCell<StretchViewport>>,
}

impl Component for WorkspaceRow {
    fn render(&mut self, width: usize) -> Vec<String> {
        self.transcript.borrow_mut().0.render(width)
    }

    fn layout_node(&self) -> Option<LayoutNode> {
        self.row.layout_node()
    }

    fn container_children(&self) -> Option<Vec<ComponentRef>> {
        self.row.container_children()
    }

    fn invalidate(&mut self) {
        self.row.invalidate();
    }
}

/// A scroll view stretched to the row height, so its content needs no intrinsic measurement.
struct StretchViewport(ScrollView);

impl Component for StretchViewport {
    fn render(&mut self, _width: usize) -> Vec<String> {
        Vec::new()
    }

    fn layout_node(&self) -> Option<LayoutNode> {
        self.0.layout_node()
    }

    fn container_children(&self) -> Option<Vec<ComponentRef>> {
        self.0.container_children()
    }

    fn invalidate(&mut self) {
        self.0.invalidate();
    }

    fn intercepts_layout_mouse(&self) -> bool {
        self.0.overscroll() == ScrollOverscroll::Contain
    }

    fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<MouseResponse> {
        if let Some(delta) = event.wheel_delta {
            // Consume wheel input at the panel boundary before the renderer falls back to the transcript.
            self.0.scroll_by(i64::from(delta));
            return Some(MouseResponse::Handled(TuiMouseEventResult::handled()));
        }
        if matches!(event.kind, TuiMouseEventType::Press | TuiMouseEventType::Click)
            && event.button == TuiMouseButton::Left
            && event.y >= 0
        {
            let content_y = self.0.handle().scroll_top().saturating_add(event.y as usize);
            let local = TuiMouseEvent { y: content_y as i32, ..event.clone() };
            let response = self.0.child().try_borrow_mut().ok()?.handle_mouse(&local);
            if response.is_some() && event.kind == TuiMouseEventType::Press {
                self.0.handle().scroll_to_start();
            }
            return response;
        }
        None
    }
}

fn workspace_row(transcript: ScrollView, sidebar: ScrollView, can_split: CanSplit) -> ComponentRef {
    let transcript = component(StretchViewport(transcript));
    let main = entry(
        transcript.clone(),
        StackEntryOptions { basis: Some(StackBasis::Fixed(0)), grow: Some(1), ..StackEntryOptions::default() },
    );
    let sidebar: ComponentRef = component(StretchViewport(sidebar));
    let compact = sidebar_entry(sidebar.clone(), can_split.clone(), SIDEBAR_MIN_COLUMNS..SIDEBAR_WIDE_COLUMNS, 30);
    let wide = sidebar_entry(sidebar, can_split, SIDEBAR_WIDE_COLUMNS..usize::MAX, 38);
    let row = HStack::new(vec![main, compact, wide], StackOptions::default());
    component(WorkspaceRow { row, transcript })
}

fn sidebar_entry(
    sidebar: ComponentRef,
    can_split: CanSplit,
    columns: std::ops::Range<usize>,
    width: usize,
) -> StackChild {
    entry(
        sidebar,
        StackEntryOptions {
            basis: Some(StackBasis::Fixed(width)),
            shrink: Some(0),
            visible: Some(Rc::new(move |viewport| {
                columns.contains(&viewport.width)
                    && viewport.height >= SIDEBAR_MIN_ROWS
                    && can_split(viewport.width, viewport.width - width)
            })),
            ..StackEntryOptions::default()
        },
    )
}

// The fullscreen painter only crops scrolled Kitty images in full-width boxes.
fn transcript_has_images(document: &ComponentRef, content_width: usize) -> bool {
    let mut chunks = Vec::new();
    document.borrow_mut().render_chunks(content_width, &mut chunks);
    chunks.iter().flat_map(|chunk| chunk.iter()).any(|line| is_image_line(line))
}

pub(super) fn scrollbar_setting(setting: FullscreenScrollbar) -> ScrollViewScrollbar {
    match setting {
        FullscreenScrollbar::Auto => ScrollViewScrollbar::Auto,
        FullscreenScrollbar::Always => ScrollViewScrollbar::Always,
        FullscreenScrollbar::Hidden => ScrollViewScrollbar::Hidden,
    }
}

pub(super) fn wheel_lines(settings: &SettingsManager) -> WheelScrollLines {
    match settings.fullscreen_wheel_scroll_lines() {
        Some(lines) => WheelScrollLines::Fixed(lines as f64),
        None => WheelScrollLines::Auto,
    }
}

pub(super) fn renderer_mode(mode: TuiMode) -> RendererMode {
    match mode {
        TuiMode::Regular => RendererMode::Regular,
        TuiMode::Fullscreen => RendererMode::Fullscreen,
    }
}

/// The `terminal.images`, `terminal.trueColor`, and `terminal.hyperlinks` settings.
pub(super) fn apply_capability_overrides(settings: &SettingsManager) {
    let (images, true_color, hyperlinks) = settings.terminal_capability_overrides();
    let images = images.map(|kind| match kind.as_deref() {
        Some("kitty") => Some(ImageProtocol::Kitty),
        Some("iterm2") => Some(ImageProtocol::Iterm2),
        _ => None,
    });
    set_capability_overrides(CapabilityOverrides { images, true_color, hyperlinks });
}

/// A renderer for `mode` on `terminal` (upstream `createInteractiveTui`).
pub(super) fn create_tui(
    mode: TuiMode,
    terminal: TerminalRef,
    settings: &SettingsManager,
    agent_dir: &Path,
    owner: Weak<InteractiveMode>,
) -> Tui {
    let options = TuiOptions {
        show_hardware_cursor: Some(settings.show_hardware_cursor()),
        log_directory: Some(agent_dir.to_path_buf()),
        env: None,
    };
    if mode == TuiMode::Regular {
        return Tui::new_main_screen(terminal, options);
    }
    fn search_match(text: &str) -> String {
        theme().bg(ThemeBg::SearchMatchBg, &theme().fg(ThemeColor::SearchMatchText, text))
    }
    let alt =
        TuiAltScreenOptions {
            wheel_scroll_lines: Some(wheel_lines(settings)),
            mouse: None,
            search_match_style: Some(Rc::new(|text: &str| theme().underline(&search_match(text)))),
            search_current_match_style: Some(Rc::new(|text: &str| theme().bold(&theme().inverse(&search_match(text))))),
            search_navigation_button_style: Some(Rc::new(|text: &str, hovered: bool| {
                if hovered { theme().underline(text) } else { text.to_string() }
            })),
            scroll_to_end_indicator: Some(Rc::new(|| {
                let shortcut = key_display_text("tui.altScreen.bottom");
                let suffix = if shortcut.is_empty() { String::new() } else { format!(" · {shortcut}") };
                let label = format!(" ↓ Jump to latest message{suffix} ");
                theme().bg(ThemeBg::SelectedBg, &theme().fg(ThemeColor::Text, &label))
            })),
            open_url: Some(Rc::new(|url: &str| pi_ai::auth::oauth::open_browser(url))),
            on_right_click_paste: Some(Rc::new(move || {
                if let Some(mode) = owner.upgrade() {
                    mode.handle_right_click_paste();
                }
            })),
            copy_on_select: Some(settings.fullscreen_copy_on_select()),
            copy_selection: Some(Rc::new(|text: String, completion: pi_tui::CopyCompletion| {
                std::thread::spawn(move || {
                    let outcome = match crate::clipboard::copy_to_clipboard(&text) {
                        Ok(()) => pi_tui::CopyOutcome::Copied,
                        Err(error) => pi_tui::CopyOutcome::Failed(Some(error.to_string())),
                    };
                    completion.complete(outcome);
                });
            })),
        };
    Tui::new_alt_screen(terminal, options, alt)
}

/// Theme host that follows the active renderer across mode switches.
pub(super) struct ModeThemeHost(pub Weak<InteractiveMode>);

impl ThemeHost for ModeThemeHost {
    fn query_terminal_colors(
        &self,
        timeout: Duration,
        on_result: Box<dyn FnOnce(pi_tui::terminal_colors::TerminalColors)>,
        on_late_reply: Box<dyn FnOnce(pi_tui::terminal_colors::TerminalColors)>,
    ) {
        match self.0.upgrade() {
            Some(mode) => ThemeHost::query_terminal_colors(&mode.tui(), timeout, on_result, on_late_reply),
            None => on_result(Default::default()),
        }
    }

    fn set_terminal_color_scheme_notifications(&self, enabled: bool) {
        if let Some(mode) = self.0.upgrade() {
            mode.tui().set_terminal_color_scheme_notifications(enabled);
        }
    }

    fn on_terminal_color_scheme_change(&self, listener: Box<dyn FnMut(TerminalTheme)>) -> Box<dyn FnOnce()> {
        match self.0.upgrade() {
            Some(mode) => ThemeHost::on_terminal_color_scheme_change(&mode.tui(), listener),
            None => Box::new(|| {}),
        }
    }

    fn invalidate(&self) {
        if let Some(mode) = self.0.upgrade() {
            mode.tui().invalidate();
        }
    }

    fn request_render(&self) {
        if let Some(mode) = self.0.upgrade() {
            mode.request_render();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_tui::layout::{get_scroll_view_box, render_layout_frame};
    use pi_tui::testing::VirtualTerminal;
    use pi_tui::{Text, TuiStopOptions, strip_terminal_sequences};

    #[test]
    fn sidebar_layout_preserves_primary_transcript_and_fits_the_viewport() {
        let transcript = ScrollView::new(
            component(Text::new(&"transcript\n".repeat(60), 0, 0)),
            ScrollViewOptions { follow: ScrollFollow::End, primary: true, ..Default::default() },
        );
        let transcript_handle = transcript.handle();
        let sidebar = ScrollView::new(
            component(Text::new("Workspace", 0, 0)),
            ScrollViewOptions { overscroll: ScrollOverscroll::Contain, ..Default::default() },
        );
        let sidebar_handle = sidebar.handle();
        let enabled = Rc::new(Cell::new(true));
        let can_split = {
            let enabled = enabled.clone();
            Rc::new(move |_, _| enabled.get())
        };
        let row = workspace_row(transcript, sidebar, can_split);

        for (columns, rows, sidebar_width) in [(104, 18, 30), (160, 24, 38), (103, 24, 0), (160, 17, 0)] {
            let frame = render_layout_frame(&row, columns, rows, Rc::new(|| {}));
            let primary = frame.primary_scroll_view.as_ref().unwrap();
            assert!(primary.ptr_eq(&transcript_handle));
            assert!(primary.is_following_end());
            let transcript = get_scroll_view_box(&frame, primary).unwrap();
            assert_eq!(transcript.rect.width, (columns - sidebar_width) as i64);
            assert_eq!(transcript.rect.height, rows as i64);
            let sidebar = get_scroll_view_box(&frame, &sidebar_handle);
            assert_eq!(sidebar.is_some(), sidebar_width > 0);
            if let Some(sidebar) = sidebar {
                assert_eq!(sidebar.rect.x, transcript.rect.width);
                assert_eq!(sidebar.rect.width, sidebar_width as i64);
                assert!(strip_terminal_sequences(&frame.lines[0]).contains("Workspace"));
            }
        }

        let inline = row.borrow_mut().render(160);
        assert!(inline[0].starts_with("transcript"));
        assert!(inline.iter().all(|line| !line.contains("Workspace")));

        let terminal = VirtualTerminal::shared(160, 24);
        let tui = Tui::new_alt_screen(terminal, TuiOptions::default(), TuiAltScreenOptions::default());
        tui.set_layout_root(Some(row.clone()));
        tui.start();
        transcript_handle.scroll_to(4, Default::default());
        tui.render_now(false).unwrap();
        tui.handle_terminal_input("\x1b[<64;150;6M");
        assert_eq!(transcript_handle.scroll_top(), 4);
        tui.handle_terminal_input("\x1b[<64;15;6M");
        assert!(transcript_handle.scroll_top() < 4);
        tui.stop(TuiStopOptions { preserve_screen: true });

        transcript_handle.scroll_to(4, Default::default());
        enabled.set(false);
        let frame = render_layout_frame(&row, 160, 24, Rc::new(|| {}));
        assert!(get_scroll_view_box(&frame, &sidebar_handle).is_none());
        assert_eq!(transcript_handle.scroll_top(), 4);
        assert!(!transcript_handle.is_following_end());
    }

    #[test]
    fn sidebar_layout_falls_back_for_inline_images() {
        struct ImageLine;
        impl pi_tui::Component for ImageLine {
            fn render(&mut self, _width: usize) -> Vec<String> {
                vec!["\x1b_Ga=p,i=1\x1b\\".into()]
            }
        }
        let document: ComponentRef = component(ImageLine);
        let can_split = {
            let document = document.clone();
            Rc::new(move |_, width| !transcript_has_images(&document, width))
        };
        let sidebar = ScrollView::new(component(Text::new("Workspace", 0, 0)), ScrollViewOptions::default());
        let sidebar_handle = sidebar.handle();
        let transcript = ScrollView::new(document, ScrollViewOptions::default());
        let row = workspace_row(transcript, sidebar, can_split);
        let frame = render_layout_frame(&row, 160, 24, Rc::new(|| {}));
        assert!(get_scroll_view_box(&frame, &sidebar_handle).is_none());
        assert!(is_image_line(&frame.lines[0]));
    }

    #[test]
    fn sidebar_click_forwards_scroll_adjusted_row() {
        struct ClickSpy {
            clicked: Rc<Cell<Option<i32>>>,
        }
        impl pi_tui::Component for ClickSpy {
            fn render(&mut self, _width: usize) -> Vec<String> {
                (0..40).map(|i| format!("Row {i}")).collect()
            }

            fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<MouseResponse> {
                if event.kind == TuiMouseEventType::Press && event.button == TuiMouseButton::Left {
                    self.clicked.set(Some(event.y));
                    return Some(MouseResponse::Handled(TuiMouseEventResult {
                        handled: true,
                        render: Some(true),
                        ..Default::default()
                    }));
                }
                None
            }
        }
        let clicked = Rc::new(Cell::new(None));
        let sidebar = ScrollView::new(
            component(ClickSpy { clicked: clicked.clone() }),
            ScrollViewOptions { overscroll: ScrollOverscroll::Contain, ..ScrollViewOptions::default() },
        );
        let sidebar_handle = sidebar.handle();
        let transcript = ScrollView::new(
            component(Text::new("Main chat", 0, 0)),
            ScrollViewOptions { primary: true, ..ScrollViewOptions::default() },
        );
        let row = workspace_row(transcript, sidebar, Rc::new(|_, _| true));
        let terminal = VirtualTerminal::shared(160, 24);
        let tui = Tui::new_alt_screen(terminal, TuiOptions::default(), TuiAltScreenOptions::default());
        tui.set_layout_root(Some(row));
        tui.start();
        tui.render_now(false).unwrap();
        sidebar_handle.scroll_to(5, Default::default());
        tui.render_now(false).unwrap();
        // Click column 135 (inside 38-col sidebar at x=122..160), 1-based row 4 -> local y=3, scroll_top=5 -> row 8.
        tui.handle_terminal_input("\x1b[<0;135;4M");
        assert_eq!(clicked.get(), Some(8));
        tui.stop(TuiStopOptions { preserve_screen: true });
    }
}
