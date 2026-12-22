//! Pure-WGSL real GPU backdrop blur & Apple Liquid Glass engine for `wgpu` / `egui-wgpu`.
//!
//! Enabled via `feature = "blur-wgpu"`. Works across `eframe` (default `wgpu` backend),
//! custom `egui-wgpu` render loops, and headless `egui_kittest` snapshot testing with
//! `#![forbid(unsafe_code)]`.
//!
//! # Architecture
//!
//! 1. **Backdrop Capture / Generation**: Either renders the active [`crate::BackdropScene`]
//!    procedurally on the GPU into a linear `Rgba16Float` source texture, or ingests a
//!    user-supplied RGBA8 wallpaper via [`WgpuBlurProvider::set_external_backdrop_rgba8`].
//! 2. **4-Level Linear Dual-Kawase Blur Pyramid**: Runs once per frame in
//!    [`egui_wgpu::CallbackTrait::prepare`] (4 downsample passes + medium & deep tent-filter
//!    upsample passes), giving smooth continuous blur from `0` to `48` pt with zero 8-bit banding.
//! 3. **Liquid Glass Composite**: Each glass surface (`GlassCard`, `GlassPanel`, `GlassSidebar`)
//!    renders a single GPU quad directly inside its reserved `ShapeIdx` slot with analytic
//!    rounded-rect SDF anti-aliasing, curved-bevel lens refraction, subtle RGB chromatic
//!    dispersion, macOS vibrancy boost, translucent glass film gradient, Jimenez IGN micro-grain,
//!    and directional 3D studio bevel speculars.
//!
//! # Quick Setup (`eframe`)
//!
//! ```ignore
//! eframe::run_native("My App", opts, Box::new(|cc| {
//!     if let Some(render_state) = cc.wgpu_render_state.as_ref() {
//!         egui_prismglass::blur_wgpu::install(&cc.egui_ctx, render_state);
//!     }
//!     Ok(Box::new(MyApp::new(cc)))
//! }))
//! ```

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};

use bytemuck::{Pod, Zeroable};
use egui::{Color32, Context, Id, Rect, Shape, Ui, ViewportId};
pub use egui_wgpu::wgpu;
use egui_wgpu::{Callback, CallbackResources, CallbackTrait, ScreenDescriptor};

use crate::blur::{BackdropBlurProvider, BackdropRequest, BlurCapability, set_blur_provider};
use crate::theme::{PrismTheme, ThemeMode};

const BACKDROP_WGSL: &str = include_str!("shaders/backdrop_studio.wgsl");
const KAWASE_DOWN_WGSL: &str = include_str!("shaders/kawase_downsample.wgsl");
const KAWASE_UP_WGSL: &str = include_str!("shaders/kawase_upsample.wgsl");
const LIQUID_GLASS_WGSL: &str = include_str!("shaders/liquid_glass_composite.wgsl");

const PYRAMID_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// Screen render-pass target configuration for [`WgpuBlurProvider`].
///
/// Match these fields to the `egui-wgpu` renderer options (for example `eframe::NativeOptions`
/// `multisampling` and `depth_buffer`) so the screen-pass pipelines never fail `wgpu` attachment
/// validation when MSAA or a depth/stencil attachment is enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WgpuBlurOptions {
    /// Color attachment texture format of the main `egui-wgpu` render pass.
    pub target_format: wgpu::TextureFormat,
    /// Multisample anti-aliasing sample count (`0` or `1` disables MSAA).
    pub msaa_samples: u32,
    /// Optional depth/stencil attachment format of the main `egui-wgpu` render pass.
    pub depth_stencil_format: Option<wgpu::TextureFormat>,
}

impl WgpuBlurOptions {
    /// Creates options targeting `target_format` with MSAA disabled (`1` sample) and no depth buffer.
    #[must_use]
    pub const fn new(target_format: wgpu::TextureFormat) -> Self {
        Self {
            target_format,
            msaa_samples: 1,
            depth_stencil_format: None,
        }
    }

    /// Sets the MSAA sample count (`0` or `1` disables MSAA; e.g. `4` for 4× MSAA).
    #[must_use]
    pub const fn with_msaa_samples(mut self, msaa_samples: u32) -> Self {
        self.msaa_samples = if msaa_samples <= 1 { 1 } else { msaa_samples };
        self
    }

    /// Sets the optional depth/stencil attachment format of the host `egui-wgpu` render pass.
    #[must_use]
    pub const fn with_depth_stencil_format(
        mut self,
        depth_stencil_format: Option<wgpu::TextureFormat>,
    ) -> Self {
        self.depth_stencil_format = depth_stencil_format;
        self
    }

    const fn normalized(self) -> Self {
        Self {
            target_format: self.target_format,
            msaa_samples: if self.msaa_samples <= 1 {
                1
            } else {
                self.msaa_samples
            },
            depth_stencil_format: self.depth_stencil_format,
        }
    }
}

/// Installs a [`WgpuBlurProvider`] configured from an `eframe` / `egui-wgpu` [`egui_wgpu::RenderState`].
///
/// Returns the shared provider handle so callers can optionally upload external backdrop images
/// via [`WgpuBlurProvider::set_external_backdrop_rgba8`], or configure MSAA / depth-stencil via
/// [`WgpuBlurProvider::set_msaa_samples`] and [`WgpuBlurProvider::set_depth_stencil_format`].
pub fn install(ctx: &Context, render_state: &egui_wgpu::RenderState) -> Arc<WgpuBlurProvider> {
    let provider = Arc::new(WgpuBlurProvider::from_render_state(render_state));
    set_blur_provider(ctx, provider.clone());
    provider
}

/// Installs a [`WgpuBlurProvider`] for an explicit target [`wgpu::TextureFormat`].
///
/// Useful for headless test harnesses (such as `egui_kittest`, which renders to
/// [`wgpu::TextureFormat::Rgba8Unorm`]) or custom `wgpu` hosts that do not expose
/// [`egui_wgpu::RenderState`] during UI construction.
pub fn install_with_format(
    ctx: &Context,
    target_format: wgpu::TextureFormat,
) -> Arc<WgpuBlurProvider> {
    install_with_options(ctx, WgpuBlurOptions::new(target_format))
}

/// Installs a [`WgpuBlurProvider`] with full screen render-pass [`WgpuBlurOptions`]
/// (target format, MSAA sample count, and optional depth/stencil attachment format).
pub fn install_with_options(ctx: &Context, options: WgpuBlurOptions) -> Arc<WgpuBlurProvider> {
    let provider = Arc::new(WgpuBlurProvider::with_options(options));
    set_blur_provider(ctx, provider.clone());
    provider
}

/// Live GPU memory, texture-reuse, and cache telemetry reported by [`WgpuBlurProvider::metrics`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WgpuBlurMetrics {
    /// Current physical resolution `[width, height]` of the cached Dual-Kawase blur pyramid.
    pub pyramid_size: [u32; 2],
    /// Number of intermediate GPU textures owned by the pyramid (6 in-place `Rgba16Float` targets).
    pub pyramid_texture_count: usize,
    /// Estimated GPU VRAM consumed by the `Rgba16Float` blur pyramid in bytes.
    pub estimated_vram_bytes: u64,
    /// Total number of times the blur pyramid textures were allocated or resized.
    pub pyramid_allocations: u64,
    /// Total number of times the full backdrop + Dual-Kawase pyramid executed on the GPU.
    pub pyramid_passes_executed: u64,
    /// Total number of frames where the cached pyramid was reused directly with `0` blur passes.
    pub pyramid_cache_hits: u64,
    /// Total number of times the dynamic glass-card uniform buffer was allocated or grown.
    pub card_buffer_allocations: u64,
    /// Number of glass surfaces rendered in the most recent frame.
    pub last_frame_card_count: usize,
}

#[derive(Clone)]
struct BackdropParams {
    canvas_top: [f32; 4],
    canvas_bottom: [f32; 4],
    orb_primary: [f32; 4],
    orb_secondary: [f32; 4],
    orb_accent: [f32; 4],
    time_secs: f32,
    intensity: f32,
    scene_id: u32,
    is_dark: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct BackdropCacheKey {
    size: [u32; 2],
    external_generation: Option<u64>,
    ext_rect_bits: [u32; 4],
    cache_epoch: u64,
    canvas_top: [u32; 4],
    canvas_bottom: [u32; 4],
    orb_primary: [u32; 4],
    orb_secondary: [u32; 4],
    orb_accent: [u32; 4],
    time_bits: u32,
    intensity_bits: u32,
    scene_id: u32,
    is_dark: bool,
}

impl BackdropCacheKey {
    fn from_parts(
        size: [u32; 2],
        ext_gen: Option<u64>,
        ext_rect_uv: [f32; 4],
        cache_epoch: u64,
        params: &BackdropParams,
    ) -> Self {
        let bits4 = |v: [f32; 4]| {
            [
                v[0].to_bits(),
                v[1].to_bits(),
                v[2].to_bits(),
                v[3].to_bits(),
            ]
        };
        Self {
            size,
            external_generation: ext_gen,
            ext_rect_bits: bits4(ext_rect_uv),
            cache_epoch,
            canvas_top: bits4(params.canvas_top),
            canvas_bottom: bits4(params.canvas_bottom),
            orb_primary: bits4(params.orb_primary),
            orb_secondary: bits4(params.orb_secondary),
            orb_accent: bits4(params.orb_accent),
            time_bits: params.time_secs.to_bits(),
            intensity_bits: params.intensity.to_bits(),
            scene_id: params.scene_id,
            is_dark: params.is_dark,
        }
    }
}

impl Default for BackdropParams {
    fn default() -> Self {
        let theme = PrismTheme::onyx();
        Self::from_theme(&theme, 0.0, 1.0)
    }
}

impl BackdropParams {
    fn from_theme(theme: &PrismTheme, time_secs: f32, intensity: f32) -> Self {
        Self {
            canvas_top: color32_to_linear_rgba(theme.palette.canvas),
            canvas_bottom: color32_to_linear_rgba(theme.palette.canvas_secondary),
            orb_primary: color32_to_linear_rgba(theme.palette.orb_primary),
            orb_secondary: color32_to_linear_rgba(theme.palette.orb_secondary),
            orb_accent: color32_to_linear_rgba(theme.palette.orb_accent),
            time_secs,
            intensity: intensity.clamp(0.0, 1.5),
            scene_id: theme.backdrop_scene.shader_id(),
            is_dark: theme.mode == ThemeMode::Dark,
        }
    }
}

struct ExternalBackdropImage {
    width: u32,
    height: u32,
    rgba8: Vec<u8>,
    generation: u64,
}

struct ExternalGpuTexture {
    view: wgpu::TextureView,
    generation: u64,
}

struct SharedBackdropState {
    options: WgpuBlurOptions,
    params: BackdropParams,
    external_image: Option<ExternalBackdropImage>,
    external_gpu_texture: Option<ExternalGpuTexture>,
    external_region_points: Option<Rect>,
    last_backdrop_render_frame: HashMap<ViewportId, u64>,
    next_generation: u64,
    cache_epoch: u64,
    metrics: WgpuBlurMetrics,
}

/// Real GPU backdrop-blur provider powered by pure-WGSL Dual-Kawase + Apple Liquid Glass optics.
pub struct WgpuBlurProvider {
    shared: Arc<RwLock<SharedBackdropState>>,
}

impl WgpuBlurProvider {
    /// Creates a new provider targeting `target_format` (MSAA disabled, no depth/stencil).
    #[must_use]
    pub fn new(target_format: wgpu::TextureFormat) -> Self {
        Self::with_options(WgpuBlurOptions::new(target_format))
    }

    /// Creates a new provider with explicit screen render-pass [`WgpuBlurOptions`].
    #[must_use]
    pub fn with_options(options: WgpuBlurOptions) -> Self {
        Self {
            shared: Arc::new(RwLock::new(SharedBackdropState {
                options: options.normalized(),
                params: BackdropParams::default(),
                external_image: None,
                external_gpu_texture: None,
                external_region_points: None,
                last_backdrop_render_frame: HashMap::new(),
                next_generation: 1,
                cache_epoch: 0,
                metrics: WgpuBlurMetrics::default(),
            })),
        }
    }

    /// Creates a new provider configured from an [`egui_wgpu::RenderState`].
    #[must_use]
    pub fn from_render_state(render_state: &egui_wgpu::RenderState) -> Self {
        Self::new(render_state.target_format)
    }

    /// Updates the MSAA sample count expected by the host `egui-wgpu` screen render pass.
    pub fn set_msaa_samples(&self, msaa_samples: u32) {
        if let Ok(mut state) = self.shared.write() {
            state.options = state.options.with_msaa_samples(msaa_samples);
        }
    }

    /// Updates the optional depth/stencil attachment format expected by the host `egui-wgpu`
    /// screen render pass.
    pub fn set_depth_stencil_format(&self, depth_stencil_format: Option<wgpu::TextureFormat>) {
        if let Ok(mut state) = self.shared.write() {
            state.options = state
                .options
                .with_depth_stencil_format(depth_stencil_format);
        }
    }

    /// Returns a snapshot of live GPU memory, texture-reuse, and cache telemetry.
    #[must_use]
    pub fn metrics(&self) -> WgpuBlurMetrics {
        self.shared
            .read()
            .map_or_else(|_| WgpuBlurMetrics::default(), |s| s.metrics)
    }

    /// Uploads a custom sRGB RGBA8 backdrop image (e.g., wallpaper, camera feed, or stage capture)
    /// to be blurred behind every glass surface instead of the procedural studio backdrop.
    ///
    /// Combine with [`Self::set_external_backdrop_region`] to place the image at a specific
    /// sub-rectangle (such as a 16:9 video preview stage) while filling surrounding margins with
    /// the theme's clean neutral canvas color.
    ///
    /// `rgba8.len()` must equal `width * height * 4`. Invalid buffers are ignored.
    pub fn set_external_backdrop_rgba8(&self, width: u32, height: u32, rgba8: Vec<u8>) {
        let expected_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4));
        if width == 0 || height == 0 || expected_len != Some(rgba8.len()) {
            return;
        }
        if let Ok(mut state) = self.shared.write() {
            let generation = state.next_generation;
            state.next_generation = state.next_generation.wrapping_add(1).max(1);
            state.external_gpu_texture = None;
            state.external_image = Some(ExternalBackdropImage {
                width,
                height,
                rgba8,
                generation,
            });
        }
    }

    /// Registers a zero-copy GPU [`wgpu::TextureView`] (e.g., live video compositor output,
    /// camera texture, or 3D viewport render target) to be blurred directly on the GPU without
    /// CPU readback.
    ///
    /// The underlying texture must have [`wgpu::TextureUsages::TEXTURE_BINDING`] and a filterable
    /// format that yields **linear** values when sampled (e.g., `Rgba8UnormSrgb`,
    /// `Bgra8UnormSrgb`, or `Rgba16Float`; sampling a non-sRGB `Rgba8Unorm` texture containing
    /// gamma-encoded sRGB bytes directly into the linear `Rgba16Float` blur pyramid will double
    /// the gamma curve). Combine with [`Self::set_external_backdrop_region`] to map the texture
    /// to a sub-rectangle (like a 16:9 Stage viewport). If you update the texture contents in
    /// place without calling this method again, call [`Self::invalidate_backdrop_cache`] each
    /// frame it changes.
    pub fn set_external_backdrop_texture(&self, view: wgpu::TextureView) {
        if let Ok(mut state) = self.shared.write() {
            let generation = state.next_generation;
            state.next_generation = state.next_generation.wrapping_add(1).max(1);
            state.external_image = None;
            state.external_gpu_texture = Some(ExternalGpuTexture { view, generation });
        }
    }

    /// Maps the external backdrop image or GPU texture to a specific logical `egui` rectangle
    /// (e.g. a 16:9 streaming stage or 3D viewport) instead of stretching it full-screen.
    ///
    /// Areas outside `region_points` are filled cleanly with the active theme's neutral canvas
    /// gradient (no diagonal bars or procedural waves). Pass `None` to stretch full-screen.
    pub fn set_external_backdrop_region(&self, region_points: Option<Rect>) {
        if let Ok(mut state) = self.shared.write() {
            state.external_region_points = region_points;
        }
    }

    /// Marks the cached Dual-Kawase blur pyramid dirty so it re-executes on the next frame.
    ///
    /// Useful when updating a registered GPU texture ([`Self::set_external_backdrop_texture`])
    /// in place every frame without replacing its [`wgpu::TextureView`].
    pub fn invalidate_backdrop_cache(&self) {
        if let Ok(mut state) = self.shared.write() {
            state.cache_epoch = state.cache_epoch.wrapping_add(1);
        }
    }

    /// Clears any custom backdrop image/texture and region mapping.
    pub fn clear_external_backdrop(&self) {
        if let Ok(mut state) = self.shared.write() {
            state.external_image = None;
            state.external_gpu_texture = None;
            state.external_region_points = None;
        }
    }
}

impl BackdropBlurProvider for WgpuBlurProvider {
    fn capability(&self) -> BlurCapability {
        BlurCapability::RealBackdrop {
            backend: "wgpu-dual-kawase",
        }
    }

    fn render_backdrop(
        &self,
        ui: &Ui,
        rect: Rect,
        theme: &PrismTheme,
        time_secs: f32,
        intensity: f32,
    ) -> bool {
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return false;
        }

        let frame_id = ui.ctx().cumulative_frame_nr();
        let viewport_id = ui.ctx().viewport_id();
        let params = BackdropParams::from_theme(theme, time_secs, intensity);
        if let Ok(mut state) = self.shared.write() {
            state.params = params.clone();
            state
                .last_backdrop_render_frame
                .insert(viewport_id, frame_id);
        }

        let callback = BackdropPaintCallback {
            shared: Arc::clone(&self.shared),
            params,
            frame_id,
            viewport_id,
        };
        ui.painter()
            .add(Callback::new_paint_callback(rect, callback));
        true
    }

    fn render_glass_surface(
        &self,
        ui: &Ui,
        _id: Id,
        request: &BackdropRequest,
    ) -> Option<Vec<Shape>> {
        if request.rect.width() <= 0.0 || request.rect.height() <= 0.0 || request.presence <= 0.001
        {
            return Some(Vec::new());
        }

        let frame_id = ui.ctx().cumulative_frame_nr();
        let viewport_id = ui.ctx().viewport_id();
        let (has_region, is_overlay) = self.shared.read().map_or((false, true), |s| {
            let has_external = s.external_image.is_some() || s.external_gpu_texture.is_some();
            // Accept both the current frame and the immediately preceding frame so widgets painted
            // before `CentralPanel` (e.g. `SidePanel::left`) still receive the grounded backdrop
            // shadow tier rather than switching to the thin overlay shadow on every frame.
            let has_backdrop = has_external
                || s.last_backdrop_render_frame
                    .get(&viewport_id)
                    .is_some_and(|&f| f == frame_id || f.saturating_add(1) == frame_id);
            (
                s.external_region_points.is_some(),
                request.translucent_overlay || !has_backdrop,
            )
        });

        if has_region {
            let theme = PrismTheme::from_ctx(ui.ctx());
            if let Ok(mut state) = self.shared.write() {
                state.params.canvas_top = color32_to_linear_rgba(theme.palette.canvas);
                state.params.canvas_bottom = color32_to_linear_rgba(theme.palette.canvas_secondary);
                state.params.is_dark = theme.mode == ThemeMode::Dark;
            }
        }

        let mut shapes = Vec::with_capacity(4);
        let max_r = (request.rect.width().min(request.rect.height()) * 0.5).max(0.0);
        let corner_radius = egui::CornerRadius::same(
            request.corner_radius.min(max_r).round().clamp(0.0, 255.0) as u8,
        );

        if is_overlay {
            // Never paint egui's filled `Shadow::as_shape` behind a translucent body: it would
            // darken the live content that shows through the glass by up to ~85 %.
            for shadow in [request.shadow, request.contact_shadow] {
                if shadow != egui::Shadow::NONE {
                    shapes.push(crate::painter::exterior_shadow_shape(
                        request.rect,
                        request.corner_radius,
                        shadow,
                    ));
                }
            }
        } else {
            // Grounded 3D dual-layer shadows are painted underneath the GPU liquid-glass quad.
            if request.shadow != egui::Shadow::NONE {
                shapes.push(Shape::from(
                    request.shadow.as_shape(request.rect, corner_radius),
                ));
            }
            if request.contact_shadow != egui::Shadow::NONE {
                shapes.push(Shape::from(
                    request.contact_shadow.as_shape(request.rect, corner_radius),
                ));
            }
        }

        let callback = GlassSurfaceCallback {
            shared: Arc::clone(&self.shared),
            request: *request,
            frame_id,
            viewport_id,
            slot_index: AtomicU32::new(u32::MAX),
        };
        shapes.push(Shape::Callback(Callback::new_paint_callback(
            request.rect,
            callback,
        )));

        Some(shapes)
    }
}

// ---------------------------------------------------------------------------
// GPU Uniform Layouts (16-byte aligned, Pod/Zeroable, zero unsafe)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BackdropUniforms {
    canvas_top: [f32; 4],
    canvas_bottom: [f32; 4],
    orb_primary: [f32; 4],
    orb_secondary: [f32; 4],
    orb_accent: [f32; 4],
    ext_rect_uv: [f32; 4],
    screen_size: [f32; 2],
    time_secs: f32,
    intensity: f32,
    scene_id: u32,
    is_dark: u32,
    target_is_srgb: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct KawaseUniforms {
    half_pixel: [f32; 2],
    offset: f32,
    pad: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GlassCardUniforms {
    rect_px: [f32; 4],
    screen_and_geom: [f32; 4],
    optics: [f32; 4],
    surface_fx: [f32; 4],
    gradient_top: [f32; 4],
    gradient_bottom: [f32; 4],
    border: [f32; 4],
    specular_top: [f32; 4],
    specular_accent: [f32; 4],
    inner_glow: [f32; 4],
    flags: [u32; 4],
}

impl GlassCardUniforms {
    fn from_request(
        req: &BackdropRequest,
        screen: &ScreenDescriptor,
        target_is_srgb: bool,
    ) -> Self {
        let ppp = screen.pixels_per_point.max(0.01);
        let min_x = req.rect.min.x * ppp;
        let min_y = req.rect.min.y * ppp;
        let width = req.rect.width() * ppp;
        let height = req.rect.height() * ppp;

        Self {
            rect_px: [min_x, min_y, width, height],
            screen_and_geom: [
                screen.size_in_pixels[0] as f32,
                screen.size_in_pixels[1] as f32,
                req.corner_radius * ppp,
                ppp,
            ],
            optics: [
                req.blur_radius * ppp,
                req.vibrancy,
                req.refraction_strength,
                req.chromatic_dispersion,
            ],
            surface_fx: [
                req.grain_intensity,
                (req.border_width * ppp).max(1.0),
                req.prism_intensity,
                req.presence,
            ],
            gradient_top: color32_to_linear_rgba(req.gradient_top),
            gradient_bottom: color32_to_linear_rgba(req.gradient_bottom),
            border: color32_to_linear_rgba(req.border),
            specular_top: color32_to_linear_rgba(req.specular_top),
            specular_accent: color32_to_linear_rgba(req.specular_accent),
            inner_glow: color32_to_linear_rgba(req.inner_glow),
            flags: [
                u32::from(req.is_dark),
                u32::from(target_is_srgb),
                u32::from(req.translucent_overlay),
                u32::from(req.edge == crate::tokens::EdgeStyle::Hairline),
            ],
        }
    }
}

/// Computes `viewport ∩ clip_rect ∩ screen` in physical top-left scissor pixels.
fn intersect_scissor(info: &egui::PaintCallbackInfo) -> Option<[u32; 4]> {
    let vp = info.viewport_in_pixels();
    let clip = info.clip_rect_in_pixels();
    let sw = i32::try_from(info.screen_size_px[0]).unwrap_or(i32::MAX);
    let sh = i32::try_from(info.screen_size_px[1]).unwrap_or(i32::MAX);
    let x0 = vp.left_px.max(clip.left_px).max(0);
    let y0 = vp.top_px.max(clip.top_px).max(0);
    let x1 = vp
        .left_px
        .saturating_add(vp.width_px)
        .min(clip.left_px.saturating_add(clip.width_px))
        .min(sw);
    let y1 = vp
        .top_px
        .saturating_add(vp.height_px)
        .min(clip.top_px.saturating_add(clip.height_px))
        .min(sh);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32])
}

// ---------------------------------------------------------------------------
// Paint Callbacks
// ---------------------------------------------------------------------------

struct BackdropPaintCallback {
    shared: Arc<RwLock<SharedBackdropState>>,
    params: BackdropParams,
    frame_id: u64,
    viewport_id: ViewportId,
}

impl CallbackTrait for BackdropPaintCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        screen_descriptor: &ScreenDescriptor,
        egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let options = self
            .shared
            .read()
            .map_or(WgpuBlurOptions::new(wgpu::TextureFormat::Rgba8Unorm), |s| {
                s.options
            });
        let engine = ensure_engine(device, options, callback_resources);
        engine.mark_backdrop_active(device, self.viewport_id, self.frame_id);
        engine.prepare_frame_pyramid(
            device,
            queue,
            screen_descriptor,
            egui_encoder,
            self.viewport_id,
            self.frame_id,
            &self.params,
            &self.shared,
        );
        Vec::new()
    }

    fn paint(
        &self,
        info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &CallbackResources,
    ) {
        let Some([sx, sy, sw, sh]) = intersect_scissor(&info) else {
            return;
        };
        let Some(engine) = callback_resources.get::<WgpuBlurEngine>() else {
            return;
        };
        let Some(vp) = engine.viewports.get(&self.viewport_id) else {
            return;
        };
        let Some(pyramid) = vp.pyramid.as_ref() else {
            return;
        };

        render_pass.set_viewport(
            0.0,
            0.0,
            info.screen_size_px[0] as f32,
            info.screen_size_px[1] as f32,
            0.0,
            1.0,
        );
        render_pass.set_scissor_rect(sx, sy, sw, sh);
        render_pass.set_pipeline(&engine.blit_screen_pipeline);
        render_pass.set_bind_group(0, &vp.backdrop_uniform_bg, &[]);
        render_pass.set_bind_group(1, &pyramid.blit_source_bg, &[]);
        render_pass.draw(0..3, 0..1);
    }
}

struct GlassSurfaceCallback {
    shared: Arc<RwLock<SharedBackdropState>>,
    request: BackdropRequest,
    frame_id: u64,
    viewport_id: ViewportId,
    slot_index: AtomicU32,
}

impl CallbackTrait for GlassSurfaceCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        screen_descriptor: &ScreenDescriptor,
        egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let (options, fallback_params, has_external) = self.shared.read().map_or_else(
            |_| {
                (
                    WgpuBlurOptions::new(wgpu::TextureFormat::Rgba8Unorm),
                    BackdropParams::default(),
                    false,
                )
            },
            |s| {
                (
                    s.options,
                    s.params.clone(),
                    s.external_image.is_some() || s.external_gpu_texture.is_some(),
                )
            },
        );
        let engine = ensure_engine(device, options, callback_resources);
        if has_external {
            engine.mark_backdrop_active(device, self.viewport_id, self.frame_id);
            engine.prepare_frame_pyramid(
                device,
                queue,
                screen_descriptor,
                egui_encoder,
                self.viewport_id,
                self.frame_id,
                &fallback_params,
                &self.shared,
            );
        } else if engine.external.is_some() {
            // Release cleared external texture VRAM immediately even when no backdrop pass runs.
            engine.external = None;
        }

        let uniforms = GlassCardUniforms::from_request(
            &self.request,
            screen_descriptor,
            engine.options.target_format.is_srgb(),
        );
        let slot = engine.push_card(device, self.viewport_id, self.frame_id, uniforms);
        self.slot_index.store(slot, Ordering::Relaxed);
        Vec::new()
    }

    fn finish_prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(engine) = callback_resources.get_mut::<WgpuBlurEngine>() {
            engine.flush_cards_to_gpu(device, queue, self.viewport_id, self.frame_id, &self.shared);
        }
        Vec::new()
    }

    fn paint(
        &self,
        info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &CallbackResources,
    ) {
        let slot = self.slot_index.load(Ordering::Relaxed);
        if slot == u32::MAX {
            return;
        }
        let Some(engine) = callback_resources.get::<WgpuBlurEngine>() else {
            return;
        };
        let Some(vp) = engine.viewports.get(&self.viewport_id) else {
            return;
        };
        if (slot as usize) >= vp.uploaded_card_count {
            return;
        }

        let composite_bg = vp
            .pyramid
            .as_ref()
            .map_or(&engine.dummy_composite_bg, |p| &p.composite_bg);

        let dynamic_offset = slot * engine.card_stride;
        render_pass.set_viewport(
            0.0,
            0.0,
            info.screen_size_px[0] as f32,
            info.screen_size_px[1] as f32,
            0.0,
            1.0,
        );
        render_pass.set_pipeline(&engine.glass_pipeline);
        render_pass.set_bind_group(0, &vp.card_uniform_bg, &[dynamic_offset]);
        render_pass.set_bind_group(1, composite_bg, &[]);
        render_pass.draw(0..6, 0..1);
    }
}

// ---------------------------------------------------------------------------
// Internal GPU Engine & Dual-Kawase Pyramid
// ---------------------------------------------------------------------------

struct RenderTarget {
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    size: [u32; 2],
}

impl RenderTarget {
    fn new(device: &wgpu::Device, width: u32, height: u32, label: &str) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: PYRAMID_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            _texture: texture,
            view,
            size: [width, height],
        }
    }
}

struct KawasePassStep {
    uniform_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

struct BlurPyramid {
    size: [u32; 2],
    vram_bytes: u64,
    // 6 in-place `Rgba16Float` targets: `down3`, `down2`, and `down1` are reused as
    // upsample targets on the return pass (`down1` holds final `blur_deep`), cutting
    // intermediate VRAM by ~17% vs allocating separate upsample textures.
    source: RenderTarget,
    down1_or_deep: RenderTarget,
    down2: RenderTarget,
    down3: RenderTarget,
    down4: RenderTarget,
    blur_med: RenderTarget,
    // Pre-built bind groups for zero per-frame allocation:
    blit_source_bg: wgpu::BindGroup,
    composite_bg: wgpu::BindGroup,
    step_down1: KawasePassStep,
    step_down2: KawasePassStep,
    step_down3: KawasePassStep,
    step_down4: KawasePassStep,
    step_med: KawasePassStep,
    step_up3: KawasePassStep,
    step_up2: KawasePassStep,
    step_deep: KawasePassStep,
}

struct UploadedExternal {
    generation: u64,
    _texture: Option<wgpu::Texture>,
    bind_group: wgpu::BindGroup,
}

/// Per-viewport mutable GPU resources (allows multiple `egui` viewports with distinct sizes
/// and overlapping frame IDs to render independently without stomping each other's pyramids
/// or dynamic card buffers).
struct ViewportGpuState {
    backdrop_uniform_buf: wgpu::Buffer,
    backdrop_uniform_bg: wgpu::BindGroup,
    copy_linear_uniform_buf: wgpu::Buffer,
    copy_linear_uniform_bg: wgpu::BindGroup,
    pyramid: Option<BlurPyramid>,
    last_backdrop_key: Option<BackdropCacheKey>,
    card_capacity: usize,
    card_uniform_buf: wgpu::Buffer,
    card_uniform_bg: wgpu::BindGroup,
    staged_cards: Vec<GlassCardUniforms>,
    staged_bytes: Vec<u8>,
    uploaded_card_count: usize,
    backdrop_active_frame_id: Option<u64>,
    pyramid_frame_id: Option<u64>,
    cards_frame_id: Option<u64>,
    flushed_frame_id: Option<u64>,
    last_seen_frame_id: u64,
}

impl ViewportGpuState {
    fn new(
        device: &wgpu::Device,
        backdrop_uniform_bgl: &wgpu::BindGroupLayout,
        card_uniform_bgl: &wgpu::BindGroupLayout,
        card_stride: u32,
        frame_id: u64,
    ) -> Self {
        let backdrop_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("prismglass_backdrop_uniform_buf"),
            size: std::mem::size_of::<BackdropUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let backdrop_uniform_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("prismglass_backdrop_uniform_bg"),
            layout: backdrop_uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: backdrop_uniform_buf.as_entire_binding(),
            }],
        });

        let copy_linear_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("prismglass_copy_linear_uniform_buf"),
            size: std::mem::size_of::<BackdropUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let copy_linear_uniform_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("prismglass_copy_linear_uniform_bg"),
            layout: backdrop_uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: copy_linear_uniform_buf.as_entire_binding(),
            }],
        });

        let card_capacity = 32;
        let (card_uniform_buf, card_uniform_bg) =
            create_card_buffer(device, card_uniform_bgl, card_stride, card_capacity);

        Self {
            backdrop_uniform_buf,
            backdrop_uniform_bg,
            copy_linear_uniform_buf,
            copy_linear_uniform_bg,
            pyramid: None,
            last_backdrop_key: None,
            card_capacity,
            card_uniform_buf,
            card_uniform_bg,
            staged_cards: Vec::with_capacity(card_capacity),
            staged_bytes: Vec::with_capacity(card_capacity * (card_stride as usize)),
            uploaded_card_count: 0,
            backdrop_active_frame_id: None,
            pyramid_frame_id: None,
            cards_frame_id: None,
            flushed_frame_id: None,
            last_seen_frame_id: frame_id,
        }
    }
}

struct WgpuBlurEngine {
    options: WgpuBlurOptions,
    sampler: wgpu::Sampler,

    // Layouts
    backdrop_uniform_bgl: wgpu::BindGroupLayout,
    single_tex_bgl: wgpu::BindGroupLayout,
    kawase_bgl: wgpu::BindGroupLayout,
    composite_tex_bgl: wgpu::BindGroupLayout,
    card_uniform_bgl: wgpu::BindGroupLayout,

    // Pipelines
    generate_backdrop_pipeline: wgpu::RenderPipeline,
    copy_external_pipeline: wgpu::RenderPipeline,
    blit_screen_pipeline: wgpu::RenderPipeline,
    kawase_down_pipeline: wgpu::RenderPipeline,
    kawase_up_pipeline: wgpu::RenderPipeline,
    glass_pipeline: wgpu::RenderPipeline,

    // Tiny 1x1 fallback bind group used when rendering Translucent Overlay glass with 0 pyramid VRAM.
    _dummy_tex: RenderTarget,
    dummy_composite_bg: wgpu::BindGroup,

    // External texture cache (shared across viewports)
    external: Option<UploadedExternal>,

    // Per-viewport pyramids, uniforms, and dynamic card staging buffers
    card_stride: u32,
    viewports: HashMap<ViewportId, ViewportGpuState>,

    // Telemetry counters
    metrics: WgpuBlurMetrics,
}

fn ensure_engine<'a>(
    device: &wgpu::Device,
    options: WgpuBlurOptions,
    resources: &'a mut CallbackResources,
) -> &'a mut WgpuBlurEngine {
    let options = options.normalized();
    let needs_recreate = resources
        .get::<WgpuBlurEngine>()
        .is_none_or(|engine| engine.options != options);
    if needs_recreate {
        resources.insert(WgpuBlurEngine::new(device, options));
    }
    resources
        .get_mut::<WgpuBlurEngine>()
        .expect("WgpuBlurEngine just inserted")
}

impl WgpuBlurEngine {
    #[allow(clippy::too_many_lines)]
    fn new(device: &wgpu::Device, options: WgpuBlurOptions) -> Self {
        let options = options.normalized();
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("prismglass_linear_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });

        let backdrop_uniform_bgl =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("prismglass_backdrop_uniform_bgl"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            });

        let single_tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("prismglass_single_tex_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let kawase_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("prismglass_kawase_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let card_uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("prismglass_card_uniform_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(
                        std::mem::size_of::<GlassCardUniforms>() as u64,
                    ),
                },
                count: None,
            }],
        });

        let composite_tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("prismglass_composite_tex_bgl"),
            entries: &[
                tex_entry(0),
                tex_entry(1),
                tex_entry(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let backdrop_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("prismglass_backdrop_wgsl"),
            source: wgpu::ShaderSource::Wgsl(BACKDROP_WGSL.into()),
        });
        let kawase_down_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("prismglass_kawase_down_wgsl"),
            source: wgpu::ShaderSource::Wgsl(KAWASE_DOWN_WGSL.into()),
        });
        let kawase_up_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("prismglass_kawase_up_wgsl"),
            source: wgpu::ShaderSource::Wgsl(KAWASE_UP_WGSL.into()),
        });
        let glass_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("prismglass_liquid_glass_wgsl"),
            source: wgpu::ShaderSource::Wgsl(LIQUID_GLASS_WGSL.into()),
        });

        let gen_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("prismglass_gen_layout"),
            bind_group_layouts: &[Some(&backdrop_uniform_bgl)],
            immediate_size: 0,
        });
        let blit_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("prismglass_blit_layout"),
            bind_group_layouts: &[Some(&backdrop_uniform_bgl), Some(&single_tex_bgl)],
            immediate_size: 0,
        });
        let kawase_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("prismglass_kawase_layout"),
            bind_group_layouts: &[Some(&kawase_bgl)],
            immediate_size: 0,
        });
        let glass_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("prismglass_glass_layout"),
            bind_group_layouts: &[Some(&card_uniform_bgl), Some(&composite_tex_bgl)],
            immediate_size: 0,
        });

        let offscreen_target = WgpuBlurOptions::new(PYRAMID_FORMAT);
        let generate_backdrop_pipeline = create_simple_pipeline(
            device,
            "prismglass_generate_backdrop",
            &gen_layout,
            &backdrop_shader,
            "vs_fullscreen",
            "fs_generate",
            offscreen_target,
            None,
        );
        let copy_external_pipeline = create_simple_pipeline(
            device,
            "prismglass_copy_external",
            &blit_layout,
            &backdrop_shader,
            "vs_fullscreen",
            "fs_blit",
            offscreen_target,
            None,
        );
        let blit_screen_pipeline = create_simple_pipeline(
            device,
            "prismglass_blit_screen",
            &blit_layout,
            &backdrop_shader,
            "vs_fullscreen",
            "fs_blit",
            options,
            None,
        );
        let kawase_down_pipeline = create_simple_pipeline(
            device,
            "prismglass_kawase_down",
            &kawase_layout,
            &kawase_down_shader,
            "vs_main",
            "fs_main",
            offscreen_target,
            None,
        );
        let kawase_up_pipeline = create_simple_pipeline(
            device,
            "prismglass_kawase_up",
            &kawase_layout,
            &kawase_up_shader,
            "vs_main",
            "fs_main",
            offscreen_target,
            None,
        );
        let glass_pipeline = create_simple_pipeline(
            device,
            "prismglass_liquid_glass",
            &glass_layout,
            &glass_shader,
            "vs_main",
            "fs_main",
            options,
            Some(wgpu::BlendState::ALPHA_BLENDING),
        );

        let align = device.limits().min_uniform_buffer_offset_alignment.max(256);
        let raw_size = std::mem::size_of::<GlassCardUniforms>() as u32;
        let card_stride = raw_size.div_ceil(align) * align;

        let dummy_tex = RenderTarget::new(device, 1, 1, "prismglass_dummy_1x1");
        let dummy_composite_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("prismglass_dummy_composite_bg"),
            layout: &composite_tex_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&dummy_tex.view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&dummy_tex.view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&dummy_tex.view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        Self {
            options,
            sampler,
            backdrop_uniform_bgl,
            single_tex_bgl,
            kawase_bgl,
            composite_tex_bgl,
            card_uniform_bgl,
            generate_backdrop_pipeline,
            copy_external_pipeline,
            blit_screen_pipeline,
            kawase_down_pipeline,
            kawase_up_pipeline,
            glass_pipeline,
            _dummy_tex: dummy_tex,
            dummy_composite_bg,
            external: None,
            card_stride,
            viewports: HashMap::new(),
            metrics: WgpuBlurMetrics::default(),
        }
    }

    fn ensure_viewport(&mut self, device: &wgpu::Device, viewport_id: ViewportId, frame_id: u64) {
        if let Some(vp) = self.viewports.get_mut(&viewport_id) {
            vp.last_seen_frame_id = frame_id;
            return;
        }
        let vp = ViewportGpuState::new(
            device,
            &self.backdrop_uniform_bgl,
            &self.card_uniform_bgl,
            self.card_stride,
            frame_id,
        );
        self.viewports.insert(viewport_id, vp);
        self.metrics.card_buffer_allocations += 1;
    }

    fn mark_backdrop_active(
        &mut self,
        device: &wgpu::Device,
        viewport_id: ViewportId,
        frame_id: u64,
    ) {
        self.ensure_viewport(device, viewport_id, frame_id);
        if let Some(vp) = self.viewports.get_mut(&viewport_id) {
            vp.backdrop_active_frame_id = Some(frame_id);
        }
    }

    fn refresh_aggregate_vram_metrics(&mut self, active_size: Option<[u32; 2]>) {
        if let Some(size) = active_size {
            self.metrics.pyramid_size = size;
        }
        let mut tex_count = 0usize;
        let mut vram_bytes = 0u64;
        for vp in self.viewports.values() {
            if let Some(p) = &vp.pyramid {
                tex_count += 6;
                vram_bytes += p.vram_bytes;
            }
        }
        self.metrics.pyramid_texture_count = tex_count;
        self.metrics.estimated_vram_bytes = vram_bytes;
    }

    fn evict_stale_viewports(&mut self, current_frame: u64) {
        if self.viewports.len() <= 1 {
            return;
        }
        let before = self.viewports.len();
        self.viewports
            .retain(|_, vp| current_frame.saturating_sub(vp.last_seen_frame_id) <= 60);
        if self.viewports.len() != before {
            self.refresh_aggregate_vram_metrics(None);
        }
    }

    fn publish_metrics(&self, shared: &Arc<RwLock<SharedBackdropState>>) {
        if let Ok(mut state) = shared.write() {
            state.metrics = self.metrics;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_frame_pyramid(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        screen: &ScreenDescriptor,
        encoder: &mut wgpu::CommandEncoder,
        viewport_id: ViewportId,
        frame_id: u64,
        params: &BackdropParams,
        shared: &Arc<RwLock<SharedBackdropState>>,
    ) {
        self.ensure_viewport(device, viewport_id, frame_id);
        self.evict_stale_viewports(frame_id);

        if self
            .viewports
            .get(&viewport_id)
            .is_some_and(|vp| vp.pyramid_frame_id == Some(frame_id))
        {
            return;
        }
        if let Some(vp) = self.viewports.get_mut(&viewport_id) {
            vp.pyramid_frame_id = Some(frame_id);
        }
        self.metrics.last_frame_card_count = 0;

        let max_dim = device.limits().max_texture_dimension_2d.max(1);
        let width = screen.size_in_pixels[0].clamp(1, max_dim);
        let height = screen.size_in_pixels[1].clamp(1, max_dim);
        let needs_resize = self
            .viewports
            .get(&viewport_id)
            .and_then(|vp| vp.pyramid.as_ref())
            .is_none_or(|p| p.size != [width, height]);
        if needs_resize {
            let pyramid = self.build_pyramid(device, queue, width, height);
            let pyramid_size = pyramid.size;
            self.metrics.pyramid_allocations += 1;
            if let Some(vp) = self.viewports.get_mut(&viewport_id) {
                vp.pyramid = Some(pyramid);
                vp.last_backdrop_key = None;
            }
            self.refresh_aggregate_vram_metrics(Some(pyramid_size));
        }

        // Synchronize optional external wallpaper / zero-copy GPU stage texture if present.
        self.sync_external_texture(device, queue, shared);

        let (ext_region_points, cache_epoch) = shared
            .read()
            .map_or((None, 0), |s| (s.external_region_points, s.cache_epoch));
        let ext_rect_uv = if let Some(region) = ext_region_points {
            let ppp = screen.pixels_per_point.max(0.01);
            let inv_w = 1.0 / (width as f32);
            let inv_h = 1.0 / (height as f32);
            // Keep un-clamped UVs so partially off-screen / scrolled stages crop naturally
            // in `fs_blit` instead of squashing into the visible viewport edge.
            [
                region.min.x * ppp * inv_w,
                region.min.y * ppp * inv_h,
                region.max.x * ppp * inv_w,
                region.max.y * ppp * inv_h,
            ]
        } else {
            [0.0, 0.0, 1.0, 1.0]
        };

        let ext_gen = self.external.as_ref().map(|ext| ext.generation);
        let cache_key = BackdropCacheKey::from_parts(
            [width, height],
            ext_gen,
            ext_rect_uv,
            cache_epoch,
            params,
        );
        let cache_hit = self.viewports.get(&viewport_id).is_some_and(|vp| {
            !needs_resize && vp.last_backdrop_key == Some(cache_key) && vp.pyramid.is_some()
        });
        if cache_hit {
            self.metrics.pyramid_cache_hits += 1;
            self.publish_metrics(shared);
            return;
        }

        let backdrop_uniform = BackdropUniforms {
            canvas_top: params.canvas_top,
            canvas_bottom: params.canvas_bottom,
            orb_primary: params.orb_primary,
            orb_secondary: params.orb_secondary,
            orb_accent: params.orb_accent,
            ext_rect_uv: [0.0, 0.0, 1.0, 1.0],
            screen_size: [width as f32, height as f32],
            time_secs: params.time_secs,
            intensity: params.intensity,
            scene_id: params.scene_id,
            is_dark: u32::from(params.is_dark),
            target_is_srgb: u32::from(self.options.target_format.is_srgb()),
            pad: 1, // Enable 8-bit sRGB dithering for the final screen blit.
        };

        let mut linear_copy_uniform = backdrop_uniform;
        linear_copy_uniform.target_is_srgb = 1;
        linear_copy_uniform.ext_rect_uv = ext_rect_uv;
        linear_copy_uniform.pad = 0; // Keep linear Rgba16Float pyramid source undithered.

        {
            let Some(vp) = self.viewports.get(&viewport_id) else {
                return;
            };
            queue.write_buffer(
                &vp.backdrop_uniform_buf,
                0,
                bytemuck::bytes_of(&backdrop_uniform),
            );
            queue.write_buffer(
                &vp.copy_linear_uniform_buf,
                0,
                bytemuck::bytes_of(&linear_copy_uniform),
            );

            let Some(pyramid) = vp.pyramid.as_ref() else {
                return;
            };

            // Pass 0: Populate linear `source` texture (either external wallpaper/stage or procedural WGSL).
            {
                let mut pass = begin_color_pass(encoder, &pyramid.source.view, "prismglass_source");
                if let Some(ext) = self.external.as_ref() {
                    pass.set_pipeline(&self.copy_external_pipeline);
                    pass.set_bind_group(0, &vp.copy_linear_uniform_bg, &[]);
                    pass.set_bind_group(1, &ext.bind_group, &[]);
                    pass.draw(0..3, 0..1);
                } else {
                    pass.set_pipeline(&self.generate_backdrop_pipeline);
                    pass.set_bind_group(0, &vp.backdrop_uniform_bg, &[]);
                    pass.draw(0..3, 0..1);
                }
            }

            // Passes 1..4: 4-level Dual-Kawase downsample chain (`1/2`, `1/4`, `1/8`, `1/16`).
            run_kawase_pass(
                encoder,
                &self.kawase_down_pipeline,
                &pyramid.step_down1,
                &pyramid.down1_or_deep.view,
                "prismglass_down1",
            );
            run_kawase_pass(
                encoder,
                &self.kawase_down_pipeline,
                &pyramid.step_down2,
                &pyramid.down2.view,
                "prismglass_down2",
            );
            run_kawase_pass(
                encoder,
                &self.kawase_down_pipeline,
                &pyramid.step_down3,
                &pyramid.down3.view,
                "prismglass_down3",
            );
            run_kawase_pass(
                encoder,
                &self.kawase_down_pipeline,
                &pyramid.step_down4,
                &pyramid.down4.view,
                "prismglass_down4",
            );

            // Pass 5: Medium blur target (`down2 -> blur_med` at 1/2 res) before `down2` is reused.
            run_kawase_pass(
                encoder,
                &self.kawase_up_pipeline,
                &pyramid.step_med,
                &pyramid.blur_med.view,
                "prismglass_blur_med",
            );

            // Passes 6..8: In-place deep frosted blur chain (`down4 -> down3 -> down2 -> down1_or_deep`).
            run_kawase_pass(
                encoder,
                &self.kawase_up_pipeline,
                &pyramid.step_up3,
                &pyramid.down3.view,
                "prismglass_up3",
            );
            run_kawase_pass(
                encoder,
                &self.kawase_up_pipeline,
                &pyramid.step_up2,
                &pyramid.down2.view,
                "prismglass_up2",
            );
            run_kawase_pass(
                encoder,
                &self.kawase_up_pipeline,
                &pyramid.step_deep,
                &pyramid.down1_or_deep.view,
                "prismglass_blur_deep",
            );
        }

        if let Some(vp) = self.viewports.get_mut(&viewport_id) {
            vp.last_backdrop_key = Some(cache_key);
        }
        self.metrics.pyramid_passes_executed += 1;
        self.publish_metrics(shared);
    }

    fn sync_external_texture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        shared: &Arc<RwLock<SharedBackdropState>>,
    ) {
        let Ok(state) = shared.read() else {
            return;
        };

        // Zero-copy GPU TextureView path takes priority when installed.
        if let Some(gpu_ext) = state.external_gpu_texture.as_ref() {
            if self
                .external
                .as_ref()
                .is_some_and(|uploaded| uploaded.generation == gpu_ext.generation)
            {
                return;
            }
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("prismglass_external_gpu_bg"),
                layout: &self.single_tex_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&gpu_ext.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            self.external = Some(UploadedExternal {
                generation: gpu_ext.generation,
                _texture: None,
                bind_group,
            });
            return;
        }

        let Some(ext) = state.external_image.as_ref() else {
            self.external = None;
            return;
        };
        if self
            .external
            .as_ref()
            .is_some_and(|uploaded| uploaded.generation == ext.generation)
        {
            return;
        }

        let max_dim = device.limits().max_texture_dimension_2d;
        let expected_len = (ext.width as usize)
            .checked_mul(ext.height as usize)
            .and_then(|pixels| pixels.checked_mul(4));
        if ext.width == 0
            || ext.height == 0
            || ext.width > max_dim
            || ext.height > max_dim
            || expected_len != Some(ext.rgba8.len())
        {
            self.external = None;
            return;
        }

        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("prismglass_external_backdrop"),
            size: wgpu::Extent3d {
                width: ext.width,
                height: ext.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &ext.rgba8,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ext.width * 4),
                rows_per_image: Some(ext.height),
            },
            wgpu::Extent3d {
                width: ext.width,
                height: ext.height,
                depth_or_array_layers: 1,
            },
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("prismglass_external_bg"),
            layout: &self.single_tex_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        self.external = Some(UploadedExternal {
            generation: ext.generation,
            _texture: Some(texture),
            bind_group,
        });
    }

    fn build_pyramid(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
    ) -> BlurPyramid {
        let w1 = (width / 2).max(1);
        let h1 = (height / 2).max(1);
        let w2 = (width / 4).max(1);
        let h2 = (height / 4).max(1);
        let w3 = (width / 8).max(1);
        let h3 = (height / 8).max(1);
        let w4 = (width / 16).max(1);
        let h4 = (height / 16).max(1);

        let source = RenderTarget::new(device, width, height, "prismglass_source");
        let down1_or_deep = RenderTarget::new(device, w1, h1, "prismglass_down1_or_deep");
        let down2 = RenderTarget::new(device, w2, h2, "prismglass_down2");
        let down3 = RenderTarget::new(device, w3, h3, "prismglass_down3");
        let down4 = RenderTarget::new(device, w4, h4, "prismglass_down4");
        let blur_med = RenderTarget::new(device, w1, h1, "prismglass_blur_med");

        // Each `Rgba16Float` texel occupies 8 bytes (4 channels × 16-bit float).
        let target_bytes = |target: &RenderTarget| -> u64 {
            u64::from(target.size[0]) * u64::from(target.size[1]) * 8
        };
        let vram_bytes = target_bytes(&source)
            + target_bytes(&down1_or_deep)
            + target_bytes(&down2)
            + target_bytes(&down3)
            + target_bytes(&down4)
            + target_bytes(&blur_med);

        let blit_source_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("prismglass_blit_source_bg"),
            layout: &self.single_tex_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&source.view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });

        let composite_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("prismglass_composite_bg"),
            layout: &self.composite_tex_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&source.view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&blur_med.view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&down1_or_deep.view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });

        let step_down1 =
            self.make_kawase_step(device, queue, &source.view, down1_or_deep.size, 1.2);
        let step_down2 =
            self.make_kawase_step(device, queue, &down1_or_deep.view, down2.size, 1.35);
        let step_down3 = self.make_kawase_step(device, queue, &down2.view, down3.size, 1.45);
        let step_down4 = self.make_kawase_step(device, queue, &down3.view, down4.size, 1.55);

        let step_med = self.make_kawase_step(device, queue, &down2.view, blur_med.size, 1.25);

        let step_up3 = self.make_kawase_step(device, queue, &down4.view, down3.size, 1.5);
        let step_up2 = self.make_kawase_step(device, queue, &down3.view, down2.size, 1.4);
        let step_deep = self.make_kawase_step(device, queue, &down2.view, down1_or_deep.size, 1.35);

        BlurPyramid {
            size: [width, height],
            vram_bytes,
            source,
            down1_or_deep,
            down2,
            down3,
            down4,
            blur_med,
            blit_source_bg,
            composite_bg,
            step_down1,
            step_down2,
            step_down3,
            step_down4,
            step_med,
            step_up3,
            step_up2,
            step_deep,
        }
    }

    fn make_kawase_step(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        src_view: &wgpu::TextureView,
        dst_size: [u32; 2],
        offset: f32,
    ) -> KawasePassStep {
        let uniform = KawaseUniforms {
            half_pixel: [0.5 / dst_size[0] as f32, 0.5 / dst_size[1] as f32],
            offset,
            pad: 0.0,
        };
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("prismglass_kawase_uniform"),
            size: std::mem::size_of::<KawaseUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&uniform_buf, 0, bytemuck::bytes_of(&uniform));
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("prismglass_kawase_step_bg"),
            layout: &self.kawase_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        KawasePassStep {
            uniform_buf,
            bind_group,
        }
    }

    fn push_card(
        &mut self,
        device: &wgpu::Device,
        viewport_id: ViewportId,
        frame_id: u64,
        uniforms: GlassCardUniforms,
    ) -> u32 {
        self.ensure_viewport(device, viewport_id, frame_id);
        self.evict_stale_viewports(frame_id);
        let Some(vp) = self.viewports.get_mut(&viewport_id) else {
            return u32::MAX;
        };
        if vp.cards_frame_id != Some(frame_id) {
            vp.cards_frame_id = Some(frame_id);
            vp.staged_cards.clear();
        }
        let slot = vp.staged_cards.len() as u32;
        vp.staged_cards.push(uniforms);
        slot
    }

    fn flush_cards_to_gpu(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        viewport_id: ViewportId,
        frame_id: u64,
        shared: &Arc<RwLock<SharedBackdropState>>,
    ) {
        let Some(vp) = self.viewports.get_mut(&viewport_id) else {
            return;
        };
        if vp.flushed_frame_id == Some(frame_id) {
            return;
        }
        vp.flushed_frame_id = Some(frame_id);

        let count = vp.staged_cards.len();
        vp.uploaded_card_count = count;
        self.metrics.last_frame_card_count = count;
        if count == 0 {
            self.publish_metrics(shared);
            return;
        }

        if count > vp.card_capacity {
            vp.card_capacity = count.next_power_of_two().max(32);
            let (buf, bg) = create_card_buffer(
                device,
                &self.card_uniform_bgl,
                self.card_stride,
                vp.card_capacity,
            );
            vp.card_uniform_buf = buf;
            vp.card_uniform_bg = bg;
            self.metrics.card_buffer_allocations += 1;
        }

        let frame_has_backdrop =
            vp.backdrop_active_frame_id == Some(frame_id) && vp.pyramid.is_some();
        if !frame_has_backdrop {
            for card in &mut vp.staged_cards {
                card.flags[2] = 1;
            }
        }

        let stride = self.card_stride as usize;
        let total_bytes = count * stride;
        vp.staged_bytes.resize(total_bytes, 0);
        let uniform_size = std::mem::size_of::<GlassCardUniforms>();
        for (idx, card) in vp.staged_cards.iter().enumerate() {
            let start = idx * stride;
            vp.staged_bytes[start..start + uniform_size].copy_from_slice(bytemuck::bytes_of(card));
        }
        queue.write_buffer(&vp.card_uniform_buf, 0, &vp.staged_bytes[..total_bytes]);
        self.publish_metrics(shared);
    }
}

fn tex_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn create_card_buffer(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    stride: u32,
    capacity: usize,
) -> (wgpu::Buffer, wgpu::BindGroup) {
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("prismglass_card_uniforms"),
        size: u64::from(stride) * (capacity as u64),
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("prismglass_card_uniforms_bg"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &buffer,
                offset: 0,
                size: wgpu::BufferSize::new(std::mem::size_of::<GlassCardUniforms>() as u64),
            }),
        }],
    });
    (buffer, bind_group)
}

#[allow(clippy::too_many_arguments)]
fn create_simple_pipeline(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    vs_entry: &str,
    fs_entry: &str,
    target: WgpuBlurOptions,
    blend: Option<wgpu::BlendState>,
) -> wgpu::RenderPipeline {
    let target = target.normalized();
    let depth_stencil = target
        .depth_stencil_format
        .map(|format| wgpu::DepthStencilState {
            format,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(vs_entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fs_entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: target.target_format,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            ..Default::default()
        },
        depth_stencil,
        multisample: wgpu::MultisampleState {
            count: target.msaa_samples,
            mask: !0,
            alpha_to_coverage_enabled: false,
        },
        multiview_mask: None,
        cache: None,
    })
}

fn begin_color_pass<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    view: &'a wgpu::TextureView,
    label: &'a str,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

fn run_kawase_pass(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline,
    step: &KawasePassStep,
    dst_view: &wgpu::TextureView,
    label: &str,
) {
    let _ = &step.uniform_buf;
    let mut pass = begin_color_pass(encoder, dst_view, label);
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, &step.bind_group, &[]);
    pass.draw(0..3, 0..1);
}

fn srgb_channel_to_linear(c: u8) -> f32 {
    let s = f32::from(c) / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn color32_to_linear_rgba(color: Color32) -> [f32; 4] {
    let [red, green, blue, alpha] = color.to_srgba_unmultiplied();
    [
        srgb_channel_to_linear(red),
        srgb_channel_to_linear(green),
        srgb_channel_to_linear(blue),
        f32::from(alpha) / 255.0,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wgpu_blur_options_normalizes_zero_msaa() {
        let opts = WgpuBlurOptions::new(wgpu::TextureFormat::Bgra8UnormSrgb)
            .with_msaa_samples(0)
            .with_depth_stencil_format(Some(wgpu::TextureFormat::Depth24Plus))
            .normalized();
        assert_eq!(opts.msaa_samples, 1);
        assert_eq!(
            opts.depth_stencil_format,
            Some(wgpu::TextureFormat::Depth24Plus)
        );
    }

    #[test]
    fn intersect_scissor_clips_viewport_to_clip_rect_and_screen() {
        let info = egui::PaintCallbackInfo {
            viewport: egui::Rect::from_min_max(egui::pos2(-20.0, 10.0), egui::pos2(120.0, 200.0)),
            clip_rect: egui::Rect::from_min_max(egui::pos2(10.0, 20.0), egui::pos2(500.0, 150.0)),
            pixels_per_point: 1.0,
            screen_size_px: [100, 140],
        };
        assert_eq!(intersect_scissor(&info), Some([10, 20, 90, 120]));

        let fractional = egui::PaintCallbackInfo {
            viewport: egui::Rect::from_min_max(egui::pos2(20.0, 40.0), egui::pos2(200.0, 160.0)),
            clip_rect: egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 400.0)),
            pixels_per_point: 0.5,
            screen_size_px: [200, 200],
        };
        assert_eq!(intersect_scissor(&fractional), Some([10, 20, 90, 60]));

        let disjoint = egui::PaintCallbackInfo {
            viewport: egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(20.0, 20.0)),
            clip_rect: egui::Rect::from_min_max(egui::pos2(30.0, 30.0), egui::pos2(60.0, 60.0)),
            pixels_per_point: 1.0,
            screen_size_px: [100, 100],
        };
        assert_eq!(intersect_scissor(&disjoint), None);
    }

    #[test]
    fn set_external_backdrop_rejects_overflowing_dimensions() {
        let provider = WgpuBlurProvider::new(wgpu::TextureFormat::Rgba8Unorm);
        provider.set_external_backdrop_rgba8(u32::MAX, u32::MAX, vec![0; 16]);
        let state = provider.shared.read().unwrap();
        assert!(state.external_image.is_none());
    }
}
