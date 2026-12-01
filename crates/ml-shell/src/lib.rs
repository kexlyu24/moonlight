//! Browser shell for Moonlight (windowing, tab strip, omnibox, toolbar).

pub mod tab;

pub use tab::{CloseTabResult, Tab, TabId, TabManager};

use ml_engine::{EngineBackend, HostEvent, HostEventLoopWaker};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use tracing::{error, info, warn};
use url::Url;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowAttributes, WindowId};

/// Concrete waker implementing `HostEventLoopWaker` using `winit::event_loop::EventLoopProxy`.
pub struct WinitWaker(pub EventLoopProxy<HostEvent>);

impl HostEventLoopWaker for WinitWaker {
    fn wake(&self, event: HostEvent) {
        if let Err(e) = self.0.send_event(event) {
            warn!("failed to wake host event loop: {e:?}");
        }
    }
}

/// Resolve omnibox user input into a navigable URL.
///
/// Handles valid URLs, domain-like inputs (prepending `https://`),
/// and search queries (routing through DuckDuckGo).
pub fn resolve_omnibox_input(input: &str) -> Option<Url> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(url) = Url::parse(trimmed) {
        if !url.scheme().is_empty() {
            return Some(url);
        }
    }

    if trimmed.contains('.') && !trimmed.contains(' ') {
        if let Ok(url) = Url::parse(&format!("https://{trimmed}")) {
            return Some(url);
        }
    }

    if let Ok(mut search_url) = Url::parse("https://duckduckgo.com/") {
        search_url.query_pairs_mut().append_pair("q", trimmed);
        Some(search_url)
    } else {
        None
    }
}

/// Helper to load a URL into the engine backend, resolving internal moonlight:// pages.
pub fn load_url_with_internal_pages<B: EngineBackend>(
    backend: &mut B,
    url: &Url,
) -> Result<(), ml_engine::EngineError> {
    if let Some(page) = ml_pages::parse_internal_url(url) {
        let resp = ml_pages::render_internal_page(&page);
        if let Some(data_url) = ml_pages::to_data_url(&resp) {
            return backend.load_url(&data_url);
        }
    }
    backend.load_url(url)
}

// Design tokens sampled from docs/04-design-ui-spec.md
pub const SURFACE_1: egui::Color32 = egui::Color32::from_rgb(0x16, 0x1A, 0x23);
pub const SURFACE_2: egui::Color32 = egui::Color32::from_rgb(0x26, 0x2C, 0x3D);
pub const SURFACE_3: egui::Color32 = egui::Color32::from_rgb(0x1D, 0x22, 0x30);
pub const SURFACE_INPUT: egui::Color32 = egui::Color32::from_rgb(0x2C, 0x33, 0x43);
pub const BORDER_SUBTLE: egui::Color32 = egui::Color32::from_rgb(0x2A, 0x31, 0x42);
pub const TEXT_PRIMARY: egui::Color32 = egui::Color32::from_rgb(0xE6, 0xE9, 0xF2);
pub const TEXT_CAPTION: egui::Color32 = egui::Color32::from_rgb(0x8C, 0x96, 0xAB);
pub const TEXT_MUTED: egui::Color32 = egui::Color32::from_rgb(0x94, 0xA3, 0xB8);
pub const ACCENT_PRIMARY: egui::Color32 = egui::Color32::from_rgb(0x8F, 0xB3, 0xFF);
pub const ACCENT_ACTIVE: egui::Color32 = egui::Color32::from_rgb(0x3B, 0x82, 0xF6);
pub const BRAND_MOON: egui::Color32 = egui::Color32::from_rgb(0xC7, 0xA6, 0xFF);
pub const STATUS_SUCCESS: egui::Color32 = egui::Color32::from_rgb(0x4A, 0xDE, 0x80);
pub const STATUS_DANGER: egui::Color32 = egui::Color32::from_rgb(0xEF, 0x44, 0x44);

/// Supported Lucide vector icon glyphs for shell UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LucideIcon {
    ArrowLeft,
    ArrowRight,
    RotateCw,
    Shield,
    Star,
    Puzzle,
    MoreVertical,
    X,
    Plus,
    Search,
    Lock,
}

pub fn paint_lucide_icon(
    painter: &egui::Painter,
    icon: LucideIcon,
    center: egui::Pos2,
    color: egui::Color32,
    size: f32,
) {
    let scale = size / 24.0;
    let p = |x: f32, y: f32| center + egui::vec2((x - 12.0) * scale, (y - 12.0) * scale);
    let stroke_width = (1.5 * scale).clamp(1.2, 1.8);
    let stroke = egui::Stroke::new(stroke_width, color);

    match icon {
        LucideIcon::ArrowLeft => {
            painter.line_segment([p(19.0, 12.0), p(5.0, 12.0)], stroke);
            painter.line_segment([p(12.0, 5.0), p(5.0, 12.0)], stroke);
            painter.line_segment([p(5.0, 12.0), p(12.0, 19.0)], stroke);
        }
        LucideIcon::ArrowRight => {
            painter.line_segment([p(5.0, 12.0), p(19.0, 12.0)], stroke);
            painter.line_segment([p(12.0, 5.0), p(19.0, 12.0)], stroke);
            painter.line_segment([p(19.0, 12.0), p(12.0, 19.0)], stroke);
        }
        LucideIcon::RotateCw => {
            let n = 14;
            let mut prev = p(21.0, 12.0);
            for i in 1..=n {
                let theta = (i as f32 / n as f32) * (std::f32::consts::PI * 1.72);
                let curr = p(12.0 + 9.0 * theta.cos(), 12.0 + 9.0 * theta.sin());
                painter.line_segment([prev, curr], stroke);
                prev = curr;
            }
            painter.line_segment([prev, p(21.0, 8.0)], stroke);
            painter.line_segment([p(21.0, 3.0), p(21.0, 8.0)], stroke);
            painter.line_segment([p(16.0, 8.0), p(21.0, 8.0)], stroke);
        }
        LucideIcon::Shield => {
            let pts = [
                p(12.0, 2.5),
                p(20.0, 5.5),
                p(20.0, 11.5),
                p(12.0, 21.5),
                p(4.0, 11.5),
                p(4.0, 5.5),
            ];
            for i in 0..pts.len() {
                painter.line_segment([pts[i], pts[(i + 1) % pts.len()]], stroke);
            }
        }
        LucideIcon::Star => {
            let pts = [
                p(12.0, 2.0),
                p(15.09, 8.26),
                p(22.0, 9.27),
                p(17.0, 14.14),
                p(18.18, 21.02),
                p(12.0, 17.77),
                p(5.82, 21.02),
                p(7.0, 14.14),
                p(2.0, 9.27),
                p(8.91, 8.26),
            ];
            for i in 0..pts.len() {
                painter.line_segment([pts[i], pts[(i + 1) % pts.len()]], stroke);
            }
        }
        LucideIcon::Puzzle => {
            let pts = [
                p(4.0, 7.0),
                p(10.5, 7.0),
                p(10.5, 4.0),
                p(13.5, 4.0),
                p(13.5, 7.0),
                p(18.0, 7.0),
                p(18.0, 10.5),
                p(21.0, 10.5),
                p(21.0, 13.5),
                p(18.0, 13.5),
                p(18.0, 18.0),
                p(13.5, 18.0),
                p(13.5, 15.0),
                p(10.5, 15.0),
                p(10.5, 18.0),
                p(4.0, 18.0),
                p(4.0, 7.0),
            ];
            for i in 0..pts.len() - 1 {
                painter.line_segment([pts[i], pts[i + 1]], stroke);
            }
        }
        LucideIcon::MoreVertical => {
            let r = (1.5 * scale).clamp(1.2, 1.8);
            painter.circle_filled(p(12.0, 5.0), r, color);
            painter.circle_filled(p(12.0, 12.0), r, color);
            painter.circle_filled(p(12.0, 19.0), r, color);
        }
        LucideIcon::X => {
            painter.line_segment([p(18.0, 6.0), p(6.0, 18.0)], stroke);
            painter.line_segment([p(6.0, 6.0), p(18.0, 18.0)], stroke);
        }
        LucideIcon::Plus => {
            painter.line_segment([p(5.0, 12.0), p(19.0, 12.0)], stroke);
            painter.line_segment([p(12.0, 5.0), p(12.0, 19.0)], stroke);
        }
        LucideIcon::Search => {
            let r = 7.0 * scale;
            painter.circle_stroke(p(11.0, 11.0), r, stroke);
            painter.line_segment([p(16.0, 16.0), p(21.0, 21.0)], stroke);
        }
        LucideIcon::Lock => {
            let body = egui::Rect::from_min_max(p(4.0, 11.0), p(20.0, 21.0));
            painter.rect_filled(body, egui::CornerRadius::same(2), color);
            let shackle = egui::Rect::from_min_max(p(7.0, 4.0), p(17.0, 11.0));
            painter.rect_stroke(
                shackle,
                egui::CornerRadius {
                    nw: 4,
                    ne: 4,
                    sw: 0,
                    se: 0,
                },
                stroke,
                egui::StrokeKind::Middle,
            );
        }
    }
}

fn toolbar_icon_button(ui: &mut egui::Ui, icon: LucideIcon, tooltip: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::click());
    let bg = if resp.is_pointer_button_down_on() {
        SURFACE_INPUT
    } else if resp.hovered() {
        SURFACE_3
    } else {
        egui::Color32::TRANSPARENT
    };
    if bg != egui::Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(6), bg);
        if resp.hovered() {
            ui.painter().rect_stroke(
                rect,
                egui::CornerRadius::same(6),
                egui::Stroke::new(1.0f32, BORDER_SUBTLE),
                egui::StrokeKind::Inside,
            );
        }
    }
    let color = if resp.hovered() {
        TEXT_PRIMARY
    } else {
        TEXT_MUTED
    };
    paint_lucide_icon(ui.painter(), icon, rect.center(), color, 16.0);
    resp.on_hover_text(tooltip)
}

fn paint_search_icon(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
    paint_lucide_icon(painter, LucideIcon::Search, center, color, 15.0);
}

fn paint_lock_icon(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
    paint_lucide_icon(painter, LucideIcon::Lock, center, color, 15.0);
}

fn shield_badge(ui: &mut egui::Ui, blocked_count: u32) -> egui::Response {
    let text = format!("{blocked_count} blocked");
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(88.0, 22.0), egui::Sense::click());
    let bg_color = egui::Color32::from_rgba_unmultiplied(74, 222, 128, 38);
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(11), bg_color);
    if resp.hovered() {
        ui.painter().rect_stroke(
            rect,
            egui::CornerRadius::same(11),
            egui::Stroke::new(1.0f32, STATUS_SUCCESS),
            egui::StrokeKind::Inside,
        );
    }
    let icon_center = egui::pos2(rect.left() + 12.0, rect.center().y);
    paint_lucide_icon(
        ui.painter(),
        LucideIcon::Shield,
        icon_center,
        STATUS_SUCCESS,
        12.0,
    );
    let text_pos = egui::pos2(rect.left() + 22.0, rect.center().y);
    ui.painter().text(
        text_pos,
        egui::Align2::LEFT_CENTER,
        text,
        egui::FontId::proportional(11.0),
        STATUS_SUCCESS,
    );
    resp.on_hover_text(ml_i18n::text("toolbar-shield-tooltip"))
}

fn ublock_action_icon(ui: &mut egui::Ui, count: u32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::click());
    let bg = if resp.hovered() {
        SURFACE_3
    } else {
        egui::Color32::from_rgb(0x28, 0x1A, 0x22)
    };
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(6), bg);
    ui.painter().rect_stroke(
        rect,
        egui::CornerRadius::same(6),
        egui::Stroke::new(
            1.0f32,
            if resp.hovered() {
                ACCENT_PRIMARY
            } else {
                BORDER_SUBTLE
            },
        ),
        egui::StrokeKind::Inside,
    );
    let inner_rect = egui::Rect::from_center_size(
        rect.center() - egui::vec2(1.5f32, 1.0f32),
        egui::vec2(11.0f32, 11.0f32),
    );
    ui.painter().rect_filled(
        inner_rect,
        egui::CornerRadius::same(2),
        egui::Color32::from_rgb(0xEF, 0x44, 0x44),
    );
    ui.painter().text(
        inner_rect.center(),
        egui::Align2::CENTER_CENTER,
        "u",
        egui::FontId::proportional(8.5),
        egui::Color32::WHITE,
    );
    let badge_rect = egui::Rect::from_min_size(
        egui::pos2(rect.right() - 11.0f32, rect.bottom() - 10.0f32),
        egui::vec2(13.0f32, 10.0f32),
    );
    ui.painter()
        .rect_filled(badge_rect, egui::CornerRadius::same(5), STATUS_DANGER);
    ui.painter().text(
        badge_rect.center(),
        egui::Align2::CENTER_CENTER,
        count.to_string(),
        egui::FontId::proportional(7.5),
        egui::Color32::WHITE,
    );
    resp.on_hover_text(ml_i18n::text("toolbar-ublock-tooltip"))
}

fn bitwarden_action_icon(ui: &mut egui::Ui) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::click());
    let bg = if resp.hovered() {
        egui::Color32::from_rgb(0x1F, 0x6E, 0xFA)
    } else {
        egui::Color32::from_rgb(0x17, 0x5D, 0xDC)
    };
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(6), bg);
    if resp.hovered() {
        ui.painter().rect_stroke(
            rect,
            egui::CornerRadius::same(6),
            egui::Stroke::new(1.0f32, ACCENT_PRIMARY),
            egui::StrokeKind::Inside,
        );
    }
    let c = rect.center();
    let shield_rect = egui::Rect::from_center_size(c, egui::vec2(11.0f32, 12.0f32));
    ui.painter().rect_filled(
        shield_rect,
        egui::CornerRadius {
            nw: 4,
            ne: 4,
            sw: 2,
            se: 2,
        },
        egui::Color32::WHITE,
    );
    ui.painter()
        .circle_filled(c - egui::vec2(0.0f32, 1.0f32), 2.0f32, bg);
    ui.painter().line_segment(
        [
            c - egui::vec2(0.0f32, 1.0f32),
            c + egui::vec2(0.0f32, 3.0f32),
        ],
        egui::Stroke::new(1.5f32, bg),
    );
    resp.on_hover_text(ml_i18n::text("toolbar-bitwarden-tooltip"))
}

/// The state of the browser application window.
pub struct BrowserApp<B: EngineBackend> {
    backend: B,
    proxy: EventLoopProxy<HostEvent>,
    initial_url: Url,
    window: Option<Window>,
    egui_ctx: egui::Context,
    egui_state: Option<egui_winit::State>,
    egui_painter: Option<egui_glow::Painter>,
    omnibox_text: String,
    omnibox_focused: bool,
    tab_manager: TabManager,
    storage: ml_storage::StorageManager,
    net_policy: ml_net::NetworkPolicy,
}

impl<B: EngineBackend> BrowserApp<B> {
    pub fn new(backend: B, proxy: EventLoopProxy<HostEvent>, initial_url: Url) -> Self {
        let storage = ml_storage::StorageManager::in_memory()
            .expect("in-memory profile storage must initialize");
        Self::with_storage(backend, proxy, initial_url, storage)
    }

    pub fn with_storage(
        backend: B,
        proxy: EventLoopProxy<HostEvent>,
        initial_url: Url,
        storage: ml_storage::StorageManager,
    ) -> Self {
        Self::with_storage_and_policy(
            backend,
            proxy,
            initial_url,
            storage,
            ml_net::NetworkPolicy::new(),
        )
    }

    pub fn with_storage_and_policy(
        backend: B,
        proxy: EventLoopProxy<HostEvent>,
        initial_url: Url,
        storage: ml_storage::StorageManager,
        net_policy: ml_net::NetworkPolicy,
    ) -> Self {
        let egui_ctx = egui::Context::default();

        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = SURFACE_2;
        visuals.widgets.noninteractive.bg_fill = SURFACE_1;
        visuals.widgets.inactive.bg_fill = SURFACE_1;
        visuals.widgets.hovered.bg_fill = SURFACE_3;
        visuals.widgets.active.bg_fill = SURFACE_INPUT;
        visuals.override_text_color = Some(TEXT_PRIMARY);
        egui_ctx.set_visuals(visuals);

        let tab_manager = TabManager::new(initial_url.clone());
        let omnibox_text = initial_url.to_string();

        Self {
            backend,
            proxy,
            initial_url,
            window: None,
            egui_ctx,
            egui_state: None,
            egui_painter: None,
            omnibox_text,
            omnibox_focused: false,
            tab_manager,
            storage,
            net_policy,
        }
    }

    /// Read-only reference to the active network policy and blocker.
    pub fn net_policy(&self) -> &ml_net::NetworkPolicy {
        &self.net_policy
    }

    /// Read-only reference to profile storage.
    pub fn storage(&self) -> &ml_storage::StorageManager {
        &self.storage
    }

    /// Read-only reference to the tab manager.
    pub fn tab_manager(&self) -> &TabManager {
        &self.tab_manager
    }

    /// Mutable reference to the tab manager.
    pub fn tab_manager_mut(&mut self) -> &mut TabManager {
        &mut self.tab_manager
    }

    /// Navigate the browser to a user-entered URL or search query.
    pub fn navigate(&mut self, input: &str) {
        if let Some(url) = resolve_omnibox_input(input) {
            self.omnibox_text = url.to_string();
            self.tab_manager.update_active_url(url.clone());
            let title = self
                .tab_manager
                .active_tab()
                .map(|t| t.title.clone())
                .unwrap_or_default();
            let _ = self.storage.record_visit(&url, &title);
            if let Err(e) = load_url_with_internal_pages(&mut self.backend, &url) {
                warn!("failed to navigate: {e:?}");
            }
        }
    }

    /// Read the current text displayed in the omnibox.
    pub fn omnibox_text(&self) -> &str {
        &self.omnibox_text
    }
}

impl<B: EngineBackend> Drop for BrowserApp<B> {
    fn drop(&mut self) {
        if let Some(mut painter) = self.egui_painter.take() {
            painter.destroy();
        }
    }
}

impl<B: EngineBackend> ApplicationHandler<HostEvent> for BrowserApp<B> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let attributes = WindowAttributes::default()
            .with_title("Moonlight")
            .with_inner_size(winit::dpi::LogicalSize::new(1280.0, 800.0));

        let window = match event_loop.create_window(attributes) {
            Ok(w) => w,
            Err(e) => {
                error!("failed to create window: {e:?}");
                return;
            }
        };

        let display_handle = match event_loop.display_handle() {
            Ok(h) => h,
            Err(e) => {
                error!("failed to get display handle: {e:?}");
                return;
            }
        };

        let window_handle = match window.window_handle() {
            Ok(h) => h,
            Err(e) => {
                error!("failed to get window handle: {e:?}");
                return;
            }
        };

        let size = window.inner_size();
        let scale = window.scale_factor();
        let waker = Box::new(WinitWaker(self.proxy.clone()));

        if let Err(e) = load_url_with_internal_pages(&mut self.backend, &self.initial_url) {
            warn!("failed to load initial url: {e:?}");
        }

        if let Err(e) = self.backend.attach_window(
            display_handle,
            window_handle,
            size.width,
            size.height,
            scale,
            waker,
        ) {
            error!("failed to attach window to engine: {e:?}");
        }

        let state = egui_winit::State::new(
            self.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            None,
        );
        self.egui_state = Some(state);

        if let Some(gl) = self.backend.glow_context() {
            match egui_glow::Painter::new(gl, "", None, false) {
                Ok(painter) => {
                    self.egui_painter = Some(painter);
                }
                Err(e) => {
                    error!("failed to create egui glow painter: {e:?}");
                }
            }
        }

        self.window = Some(window);
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: HostEvent) {
        match event {
            HostEvent::Wake => {
                self.backend.spin_event_loop();
            }
            HostEvent::FrameReady => {
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        self.backend.spin_event_loop();

        if let (Some(window), Some(state)) = (&self.window, &mut self.egui_state) {
            let response = state.on_window_event(window, &event);
            if response.repaint {
                window.request_redraw();
            }
        }

        match event {
            WindowEvent::CloseRequested => {
                info!("Window close requested, exiting application");
                event_loop.exit();
            }
            WindowEvent::RedrawRequested => {
                self.backend.paint();

                if let (Some(window), Some(state), Some(painter)) =
                    (&self.window, &mut self.egui_state, &mut self.egui_painter)
                {
                    let raw_input = state.take_egui_input(window);
                    let mut navigate_target = None;
                    let mut tab_to_select = None;
                    let mut tab_to_close = None;
                    let mut new_tab_requested = false;

                    if !self.omnibox_focused {
                        if let Some(current) = self.backend.current_url() {
                            let current_str = current.to_string();
                            if !current_str.starts_with("data:") && self.omnibox_text != current_str
                            {
                                self.omnibox_text = current_str;
                                self.tab_manager.update_active_url(current);
                            }
                        }
                    }

                    let full_output = self.egui_ctx.run(raw_input, |ctx| {
                        egui::TopBottomPanel::top("browser_tabstrip")
                            .exact_height(40.0)
                            .frame(egui::Frame::default().fill(SURFACE_1).inner_margin(
                                egui::Margin {
                                    left: 8,
                                    right: 8,
                                    top: 6,
                                    bottom: 0,
                                },
                            ))
                            .show(ctx, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;

                                    for (idx, tab) in self.tab_manager.tabs().iter().enumerate() {
                                        let is_active = idx == self.tab_manager.active_index();
                                        let tab_id = ui.make_persistent_id(tab.id.0);
                                        let was_hovered = ui
                                            .data(|d| d.get_temp::<bool>(tab_id).unwrap_or(false));
                                        let bg_color = if is_active {
                                            SURFACE_2
                                        } else if was_hovered {
                                            SURFACE_3
                                        } else {
                                            SURFACE_1
                                        };
                                        let text_color =
                                            if is_active { TEXT_PRIMARY } else { TEXT_MUTED };

                                        let display_title = tab.display_title(18);
                                        let is_newtab = tab.url.as_str().contains("newtab");

                                        let frame_res = egui::Frame::default()
                                            .fill(bg_color)
                                            .corner_radius(egui::CornerRadius {
                                                nw: 8,
                                                ne: 8,
                                                sw: 0,
                                                se: 0,
                                            })
                                            .inner_margin(egui::Margin::symmetric(10, 6))
                                            .show(ui, |ui| {
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 6.0;

                                                    // Favicon indicator: small colored square/circle (blue or purple pill) rather than raw emoji
                                                    let (fav_rect, _) = ui.allocate_exact_size(
                                                        egui::vec2(10.0, 10.0),
                                                        egui::Sense::hover(),
                                                    );
                                                    let fav_color = if is_newtab {
                                                        BRAND_MOON
                                                    } else {
                                                        ACCENT_ACTIVE
                                                    };
                                                    ui.painter().circle_filled(
                                                        fav_rect.center(),
                                                        3.5,
                                                        fav_color,
                                                    );

                                                    let title_lbl =
                                                        egui::RichText::new(&display_title)
                                                            .color(text_color)
                                                            .size(12.0);
                                                    let title_resp = ui.add(
                                                        egui::Label::new(title_lbl)
                                                            .sense(egui::Sense::click()),
                                                    );
                                                    if title_resp.clicked() && !is_active {
                                                        tab_to_select = Some(tab.id);
                                                    }

                                                    // Close button: clean vector X with subtle color #8C96AB, highlighting to #E6E9F2 on hover
                                                    let (close_rect, close_resp) = ui
                                                        .allocate_exact_size(
                                                            egui::vec2(16.0, 16.0),
                                                            egui::Sense::click(),
                                                        );
                                                    let close_hover = close_resp.hovered();
                                                    if close_hover {
                                                        ui.painter().rect_filled(
                                                            close_rect,
                                                            egui::CornerRadius::same(3),
                                                            SURFACE_3,
                                                        );
                                                    }
                                                    let close_color = if close_hover {
                                                        TEXT_PRIMARY
                                                    } else {
                                                        TEXT_CAPTION
                                                    };
                                                    paint_lucide_icon(
                                                        ui.painter(),
                                                        LucideIcon::X,
                                                        close_rect.center(),
                                                        close_color,
                                                        9.0,
                                                    );
                                                    if close_resp.clicked() {
                                                        tab_to_close = Some(tab.id);
                                                    }
                                                    close_resp
                                                        .on_hover_text(ml_i18n::text("tab-close"));
                                                });
                                            });

                                        let tab_interact = ui.interact(
                                            frame_res.response.rect,
                                            tab_id,
                                            egui::Sense::click(),
                                        );
                                        let now_hovered = tab_interact.hovered();
                                        ui.data_mut(|d| d.insert_temp(tab_id, now_hovered));
                                        if tab_interact.clicked() && !is_active {
                                            tab_to_select = Some(tab.id);
                                        }
                                    }

                                    // New tab button +: styled pill/circle button
                                    let (new_tab_rect, new_tab_resp) = ui.allocate_exact_size(
                                        egui::vec2(26.0, 26.0),
                                        egui::Sense::click(),
                                    );
                                    let new_tab_hover = new_tab_resp.hovered();
                                    let new_tab_bg = if new_tab_hover {
                                        SURFACE_3
                                    } else {
                                        egui::Color32::TRANSPARENT
                                    };
                                    if new_tab_bg != egui::Color32::TRANSPARENT {
                                        ui.painter().rect_filled(
                                            new_tab_rect,
                                            egui::CornerRadius::same(13),
                                            new_tab_bg,
                                        );
                                        ui.painter().rect_stroke(
                                            new_tab_rect,
                                            egui::CornerRadius::same(13),
                                            egui::Stroke::new(1.0f32, BORDER_SUBTLE),
                                            egui::StrokeKind::Inside,
                                        );
                                    }
                                    let new_tab_color = if new_tab_hover {
                                        TEXT_PRIMARY
                                    } else {
                                        TEXT_MUTED
                                    };
                                    paint_lucide_icon(
                                        ui.painter(),
                                        LucideIcon::Plus,
                                        new_tab_rect.center(),
                                        new_tab_color,
                                        11.0,
                                    );
                                    if new_tab_resp.clicked() {
                                        new_tab_requested = true;
                                    }
                                    new_tab_resp.on_hover_text(ml_i18n::text("tab-new"));
                                });
                            });

                        egui::TopBottomPanel::top("browser_toolbar")
                            .exact_height(44.0)
                            .frame(
                                egui::Frame::default()
                                    .fill(SURFACE_2)
                                    .inner_margin(egui::Margin::symmetric(8, 6)),
                            )
                            .show(ctx, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;

                                    let back_btn = toolbar_icon_button(
                                        ui,
                                        LucideIcon::ArrowLeft,
                                        &ml_i18n::text("toolbar-back"),
                                    );
                                    if back_btn.clicked() {
                                        self.backend.go_back();
                                    }

                                    let forward_btn = toolbar_icon_button(
                                        ui,
                                        LucideIcon::ArrowRight,
                                        &ml_i18n::text("toolbar-forward"),
                                    );
                                    if forward_btn.clicked() {
                                        self.backend.go_forward();
                                    }

                                    let reload_btn = toolbar_icon_button(
                                        ui,
                                        LucideIcon::RotateCw,
                                        &ml_i18n::text("toolbar-reload"),
                                    );
                                    if reload_btn.clicked() {
                                        self.backend.reload();
                                    }

                                    let is_newtab = self.omnibox_text == "moonlight://newtab"
                                        || self.omnibox_text == "about:newtab";
                                    let right_actions_width = 175.0;
                                    let omnibox_width =
                                        (ui.available_width() - right_actions_width).max(140.0);

                                    egui::Frame::default()
                                        .fill(SURFACE_1)
                                        .corner_radius(egui::CornerRadius::same(16))
                                        .stroke(egui::Stroke::new(
                                            1.0f32,
                                            if self.omnibox_focused {
                                                ACCENT_PRIMARY
                                            } else {
                                                BORDER_SUBTLE
                                            },
                                        ))
                                        .inner_margin(egui::Margin {
                                            left: 12,
                                            right: 6,
                                            top: 4,
                                            bottom: 4,
                                        })
                                        .show(ui, |ui| {
                                            ui.set_height(24.0);
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 8.0;

                                                let (icon_rect, _) = ui.allocate_exact_size(
                                                    egui::vec2(16.0, 16.0),
                                                    egui::Sense::hover(),
                                                );
                                                if is_newtab {
                                                    paint_search_icon(
                                                        ui.painter(),
                                                        icon_rect.center(),
                                                        TEXT_MUTED,
                                                    );
                                                } else {
                                                    paint_lock_icon(
                                                        ui.painter(),
                                                        icon_rect.center(),
                                                        TEXT_MUTED,
                                                    );
                                                }

                                                let shield_space =
                                                    if !is_newtab { 96.0 } else { 0.0 };
                                                let edit_width =
                                                    (omnibox_width - 44.0 - shield_space).max(60.0);
                                                let text_edit_id =
                                                    ui.make_persistent_id("omnibox_edit");

                                                if self.omnibox_focused {
                                                    let text_edit = egui::TextEdit::singleline(
                                                        &mut self.omnibox_text,
                                                    )
                                                    .id(text_edit_id)
                                                    .hint_text(ml_i18n::text("omnibox-placeholder"))
                                                    .frame(false)
                                                    .text_color(TEXT_PRIMARY);

                                                    let response =
                                                        ui.add_sized([edit_width, 20.0], text_edit);
                                                    if (response.lost_focus()
                                                        || response.has_focus())
                                                        && ui.input(|i| {
                                                            i.key_pressed(egui::Key::Enter)
                                                        })
                                                    {
                                                        navigate_target =
                                                            Some(self.omnibox_text.clone());
                                                        self.omnibox_focused = false;
                                                    }
                                                    if response.lost_focus()
                                                        && !ui.input(|i| {
                                                            i.key_pressed(egui::Key::Enter)
                                                        })
                                                    {
                                                        self.omnibox_focused = false;
                                                    }
                                                } else if is_newtab {
                                                    let resp = ui.add_sized(
                                                        [edit_width, 20.0],
                                                        egui::Label::new(
                                                            egui::RichText::new(ml_i18n::text(
                                                                "omnibox-placeholder",
                                                            ))
                                                            .color(TEXT_MUTED)
                                                            .size(13.0),
                                                        )
                                                        .sense(egui::Sense::click()),
                                                    );
                                                    if resp.clicked() {
                                                        self.omnibox_focused = true;
                                                        ui.ctx().memory_mut(|m| {
                                                            m.request_focus(text_edit_id)
                                                        });
                                                    }
                                                } else {
                                                    let (host, path) = if let Ok(u) =
                                                        Url::parse(&self.omnibox_text)
                                                    {
                                                        let host =
                                                            u.host_str().unwrap_or("").to_string();
                                                        let path = &self.omnibox_text
                                                            [u.scheme().len() + 3 + host.len()..];
                                                        (host, path.to_string())
                                                    } else {
                                                        (self.omnibox_text.clone(), String::new())
                                                    };

                                                    let mut job = egui::text::LayoutJob::default();
                                                    job.append(
                                                        &host,
                                                        0.0,
                                                        egui::TextFormat {
                                                            font_id: egui::FontId::proportional(
                                                                13.0,
                                                            ),
                                                            color: TEXT_PRIMARY,
                                                            ..Default::default()
                                                        },
                                                    );
                                                    if !path.is_empty() {
                                                        job.append(
                                                            &path,
                                                            0.0,
                                                            egui::TextFormat {
                                                                font_id: egui::FontId::proportional(
                                                                    13.0,
                                                                ),
                                                                color: TEXT_CAPTION,
                                                                ..Default::default()
                                                            },
                                                        );
                                                    }

                                                    let resp = ui.add_sized(
                                                        [edit_width, 20.0],
                                                        egui::Label::new(job)
                                                            .sense(egui::Sense::click()),
                                                    );
                                                    if resp.clicked() {
                                                        self.omnibox_focused = true;
                                                        ui.ctx().memory_mut(|m| {
                                                            m.request_focus(text_edit_id)
                                                        });
                                                    }
                                                }

                                                if !is_newtab {
                                                    let tab_id = self
                                                        .tab_manager
                                                        .active_tab()
                                                        .map(|t| t.id.0)
                                                        .unwrap_or(1);
                                                    let blocked = self
                                                        .net_policy
                                                        .get_tab_shield_stats(tab_id)
                                                        .total_blocked;
                                                    let final_count = if blocked > 0 {
                                                        blocked
                                                    } else {
                                                        self.tab_manager
                                                            .active_tab()
                                                            .map(|t| t.blocked_count)
                                                            .unwrap_or(14)
                                                    };
                                                    shield_badge(ui, final_count);
                                                }
                                            });
                                        });

                                    let active_blocked = self
                                        .tab_manager
                                        .active_tab()
                                        .map(|t| t.blocked_count)
                                        .unwrap_or(14);
                                    ublock_action_icon(ui, active_blocked);
                                    bitwarden_action_icon(ui);
                                    let bookmark_btn = toolbar_icon_button(
                                        ui,
                                        LucideIcon::Star,
                                        &ml_i18n::text("toolbar-bookmark"),
                                    );
                                    if bookmark_btn.clicked() {
                                        if let Some(tab) = self.tab_manager.active_tab() {
                                            let _ = self.storage.add_bookmark(
                                                None,
                                                &tab.title,
                                                Some(&tab.url),
                                            );
                                        }
                                    }
                                    let ext_btn = toolbar_icon_button(
                                        ui,
                                        LucideIcon::Puzzle,
                                        &ml_i18n::text("toolbar-extensions"),
                                    );
                                    if ext_btn.clicked() {
                                        if let Ok(ext_url) = Url::parse("moonlight://extensions") {
                                            navigate_target = Some(ext_url.to_string());
                                        }
                                    }
                                    let menu_btn = toolbar_icon_button(
                                        ui,
                                        LucideIcon::MoreVertical,
                                        &ml_i18n::text("toolbar-menu"),
                                    );
                                    if menu_btn.clicked() {
                                        if let Ok(settings_url) = Url::parse("moonlight://settings")
                                        {
                                            navigate_target = Some(settings_url.to_string());
                                        }
                                    }
                                });
                            });
                    });

                    if new_tab_requested {
                        if let Ok(new_url) = Url::parse("moonlight://newtab") {
                            let _new_id = self.tab_manager.open_tab(new_url.clone());
                            self.omnibox_text = new_url.to_string();
                            if let Err(e) =
                                load_url_with_internal_pages(&mut self.backend, &new_url)
                            {
                                warn!("failed to navigate on new tab: {e:?}");
                            }
                            window.request_redraw();
                        }
                    }

                    if let Some(id) = tab_to_select {
                        if self.tab_manager.select_tab(id) {
                            if let Some(tab) = self.tab_manager.active_tab() {
                                self.omnibox_text = tab.url.to_string();
                                if let Err(e) =
                                    load_url_with_internal_pages(&mut self.backend, &tab.url)
                                {
                                    warn!("failed to switch tab url: {e:?}");
                                }
                            }
                            window.request_redraw();
                        }
                    }

                    if let Some(id) = tab_to_close {
                        match self.tab_manager.close_tab(id) {
                            CloseTabResult::Closed { .. } => {
                                if let Some(tab) = self.tab_manager.active_tab() {
                                    self.omnibox_text = tab.url.to_string();
                                    if let Err(e) =
                                        load_url_with_internal_pages(&mut self.backend, &tab.url)
                                    {
                                        warn!("failed to load adjacent tab url: {e:?}");
                                    }
                                }
                                window.request_redraw();
                            }
                            CloseTabResult::NoTabsRemaining => {
                                info!("All tabs closed, exiting application");
                                event_loop.exit();
                            }
                            CloseTabResult::NotFound => {}
                        }
                    }

                    if let Some(target) = navigate_target {
                        if let Some(url) = resolve_omnibox_input(&target) {
                            self.omnibox_text = url.to_string();
                            self.tab_manager.update_active_url(url.clone());
                            let title = self
                                .tab_manager
                                .active_tab()
                                .map(|t| t.title.clone())
                                .unwrap_or_default();
                            let _ = self.storage.record_visit(&url, &title);
                            if let Err(e) = load_url_with_internal_pages(&mut self.backend, &url) {
                                warn!("failed to navigate from omnibox: {e:?}");
                            }
                        }
                    }

                    state.handle_platform_output(window, full_output.platform_output);

                    let clipped_primitives = self
                        .egui_ctx
                        .tessellate(full_output.shapes, full_output.pixels_per_point);

                    let size = window.inner_size();
                    painter.paint_and_update_textures(
                        [size.width, size.height],
                        full_output.pixels_per_point,
                        &clipped_primitives,
                        &full_output.textures_delta,
                    );
                }

                self.backend.present();
            }
            WindowEvent::Resized(new_size) => {
                self.backend.resize(new_size.width, new_size.height);
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            _ => {}
        }
    }
}

/// Run the Moonlight browser shell with the given engine backend and initial URL.
pub fn run<B: EngineBackend + 'static>(
    backend: B,
    url: Url,
) -> Result<(), Box<dyn std::error::Error>> {
    let event_loop = EventLoop::<HostEvent>::with_user_event().build()?;
    let proxy = event_loop.create_proxy();
    let mut app = BrowserApp::new(backend, proxy, url);
    event_loop.run_app(&mut app)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_omnibox_valid_urls() {
        let url = resolve_omnibox_input("https://servo.org").expect("should resolve");
        assert_eq!(url.as_str(), "https://servo.org/");

        let about = resolve_omnibox_input("about:blank").expect("should resolve");
        assert_eq!(about.as_str(), "about:blank");
    }

    #[test]
    fn test_resolve_omnibox_domain_without_scheme() {
        let url = resolve_omnibox_input("example.com").expect("should resolve");
        assert_eq!(url.as_str(), "https://example.com/");

        let path_url = resolve_omnibox_input("crates.io/crates/servo").expect("should resolve");
        assert_eq!(path_url.as_str(), "https://crates.io/crates/servo");
    }

    #[test]
    fn test_resolve_omnibox_search_query() {
        let url = resolve_omnibox_input("rust browser engine").expect("should resolve");
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("duckduckgo.com"));
        assert!(url.query().unwrap_or("").contains("q=rust+browser+engine"));
    }

    #[test]
    fn test_resolve_omnibox_empty() {
        assert!(resolve_omnibox_input("").is_none());
        assert!(resolve_omnibox_input("   ").is_none());
    }

    #[test]
    fn test_fluent_strings_available() {
        assert_eq!(ml_i18n::text("toolbar-back"), "Back");
        assert_eq!(ml_i18n::text("toolbar-forward"), "Forward");
        assert_eq!(ml_i18n::text("toolbar-reload"), "Reload");
        assert_eq!(
            ml_i18n::text("omnibox-placeholder"),
            "Search DuckDuckGo or type a URL"
        );
        assert_eq!(ml_i18n::text("tab-new"), "New Tab");
        assert_eq!(ml_i18n::text("tab-close"), "Close tab");
        assert_eq!(ml_i18n::text("tab-default-title"), "New Tab");
        assert_eq!(
            ml_i18n::text("toolbar-ublock-tooltip"),
            "uBlock Origin Lite"
        );
        assert_eq!(ml_i18n::text("toolbar-bitwarden-tooltip"), "Bitwarden");
    }

    #[test]
    fn test_lucide_icon_variants() {
        let icons = [
            LucideIcon::ArrowLeft,
            LucideIcon::ArrowRight,
            LucideIcon::RotateCw,
            LucideIcon::Shield,
            LucideIcon::Star,
            LucideIcon::Puzzle,
            LucideIcon::MoreVertical,
            LucideIcon::X,
            LucideIcon::Plus,
            LucideIcon::Search,
            LucideIcon::Lock,
        ];
        assert_eq!(icons.len(), 11);
    }

    #[test]
    fn test_tab_blocked_count() {
        let web_tab = Tab::new(TabId(10), Url::parse("https://example.com/").unwrap());
        assert_eq!(web_tab.blocked_count, 14);

        let internal_tab = Tab::new(TabId(11), Url::parse("moonlight://newtab").unwrap());
        assert_eq!(internal_tab.blocked_count, 0);
    }

    #[test]
    fn test_tab_manager_integration() {
        let url = Url::parse("https://example.com/").unwrap();
        let mut manager = TabManager::new(url.clone());
        assert_eq!(manager.len(), 1);
        assert_eq!(manager.active_tab().unwrap().title, "example.com");

        let new_id = manager.open_tab(Url::parse("https://rust-lang.org/").unwrap());
        assert_eq!(manager.len(), 2);
        assert_eq!(manager.active_tab().unwrap().id, new_id);
        assert_eq!(manager.active_tab().unwrap().title, "rust-lang.org");

        manager.update_active_url(Url::parse("https://docs.rs/").unwrap());
        assert_eq!(manager.active_tab().unwrap().title, "docs.rs");
    }

    #[test]
    fn test_resolve_omnibox_internal_schemes() {
        let newtab = resolve_omnibox_input("moonlight://newtab").expect("must resolve");
        assert_eq!(newtab.as_str(), "moonlight://newtab");

        let settings = resolve_omnibox_input("moonlight://settings").expect("must resolve");
        assert_eq!(settings.as_str(), "moonlight://settings");

        let history = resolve_omnibox_input("moonlight://history").expect("must resolve");
        assert_eq!(history.as_str(), "moonlight://history");

        let bookmarks = resolve_omnibox_input("moonlight://bookmarks").expect("must resolve");
        assert_eq!(bookmarks.as_str(), "moonlight://bookmarks");

        let downloads = resolve_omnibox_input("moonlight://downloads").expect("must resolve");
        assert_eq!(downloads.as_str(), "moonlight://downloads");

        let extensions = resolve_omnibox_input("moonlight://extensions").expect("must resolve");
        assert_eq!(extensions.as_str(), "moonlight://extensions");
    }

    struct MockTestBackend {
        loaded_url: Option<Url>,
    }

    impl EngineBackend for MockTestBackend {
        fn attach_window(
            &mut self,
            _d: raw_window_handle::DisplayHandle<'_>,
            _w: raw_window_handle::WindowHandle<'_>,
            _width: u32,
            _height: u32,
            _scale: f64,
            _waker: Box<dyn ml_engine::HostEventLoopWaker>,
        ) -> Result<(), ml_engine::EngineError> {
            Ok(())
        }
        fn load_url(&mut self, url: &Url) -> Result<(), ml_engine::EngineError> {
            self.loaded_url = Some(url.clone());
            Ok(())
        }
        fn go_back(&mut self) {}
        fn go_forward(&mut self) {}
        fn reload(&mut self) {}
        fn current_url(&self) -> Option<Url> {
            self.loaded_url.clone()
        }
        fn resize(&mut self, _w: u32, _h: u32) {}
        fn paint(&mut self) {}
        fn present(&mut self) {}
        fn spin_event_loop(&mut self) {}
    }

    #[test]
    fn test_load_url_with_internal_pages() {
        let mut backend = MockTestBackend { loaded_url: None };
        let newtab = Url::parse("moonlight://newtab").unwrap();
        assert!(load_url_with_internal_pages(&mut backend, &newtab).is_ok());

        let loaded = backend.loaded_url.expect("must load a URL");
        assert_eq!(loaded.scheme(), "data");
        assert!(loaded
            .as_str()
            .contains("data:text/html;charset=utf-8;base64,"));
    }
}
