//! Two ways to put the hint picture on screen:
//! a transactional DirectComposition surface drawn by Direct2D on Direct3D 11, and a layered window fed by
//! `UpdateLayeredWindow`. Both draw the same Direct2D/DirectWrite picture in one pass with grayscale text; what is
//! drawn (the hint, the list, the icon) is a painter function, so the hint window and the list window share the
//! surfaces and their recovery.

use crate::{
    Rect,
    geometry::{ListPlaced, Placed},
    look::{IconMark, Look, Rgba, Theme},
};
use windows::{
    Foundation::{Size, TimeSpan},
    Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat},
    UI::Composition::{
        AnimationStopBehavior, CompositionDrawingSurface, CompositionGraphicsDevice, Compositor,
        ContainerVisual, Desktop::DesktopWindowTarget, SpriteVisual,
    },
    Win32::{
        Foundation::{COLORREF, ERROR_TIMEOUT, HWND, POINT, RECT, SIZE},
        Graphics::{
            Direct2D::Common::{D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT},
            Direct2D::{
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_PRIMITIVE_BLEND_COPY, D2D1_PRIMITIVE_BLEND_SOURCE_OVER,
                D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
                D2D1_RENDER_TARGET_TYPE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
                D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateDevice, D2D1CreateFactory,
                ID2D1DCRenderTarget, ID2D1DeviceContext, ID2D1Factory, ID2D1RenderTarget, ID2D1SolidColorBrush,
            },
            Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP},
            Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device},
            DirectWrite::{IDWriteTextLayout, DWRITE_TEXT_RANGE},
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Dxgi::{
                DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, IDXGIDevice,
            },
            Gdi::{
                AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC,
                CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HDC, HGDIOBJ, SelectObject,
            },
        },
        System::{Threading::GetCurrentThreadId, WinRT::Composition::{
            ICompositionDrawingSurfaceInterop, ICompositorDesktopInterop, ICompositorInterop,
        }},
        UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, PostMessageW, PostThreadMessageW,
            TranslateMessage, ULW_ALPHA, UpdateLayeredWindow, WM_TIMER,
        },
    },
    core::{HRESULT, HSTRING, Interface},
};
use windows_numerics::{Vector2, Vector3};

/// `D2DERR_RECREATE_TARGET`: the Direct2D target lost its device.
pub(crate) const D2DERR_RECREATE_TARGET: HRESULT = HRESULT(0x8899_000Cu32 as i32);

/// Errors after which the devices are recreated instead of reported.
pub(crate) fn is_device_loss(code: HRESULT) -> bool {
    [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DEVICE_HUNG, D2DERR_RECREATE_TARGET].contains(&code)
}

pub(crate) type Step<T> = Result<T, (&'static str, windows::core::Error)>;

pub(crate) fn at<T>(step: &'static str, result: windows::core::Result<T>) -> Step<T> {
    result.map_err(|error| (step, error))
}

fn color(c: Rgba) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: c.r, g: c.g, b: c.b, a: c.a }
}

fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

fn rounded(l: f32, t: f32, r: f32, b: f32, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect: rect(l, t, r, b), radiusX: radius.max(0.0), radiusY: radius.max(0.0) }
}

/// The mirror panel's colours and corner radius in pixels.
pub(crate) struct Panel<'a> {
    pub theme: &'a Theme,
    pub corner: f32,
}

/// What one hint frame shows.
pub(crate) struct Picture<'a> {
    pub layout: &'a IDWriteTextLayout,
    pub width_scale:f32,
    pub placed: &'a Placed,
    pub ink: Rgba,
    pub panel: Option<Panel<'a>>,
    /// A wrapped hint: every line's layout and top-left in the window, drawn instead of `layout`.
    pub lines: &'a [(&'a IDWriteTextLayout, (f32, f32), u32, u32)],
    /// UTF-16 range represented by the main layout (a panel trims leading whitespace).
    pub text_range: (u32, u32),
    pub fades: &'a [crate::text_fade::Range],
    /// The plates under the inline fragments: fill and rounded rectangle (left, top, right,
    /// bottom, corner) in the picture, under the text.
    pub plates: &'a [(Rgba, (f32, f32, f32, f32, f32))],
}

/// Paints within a drawing session opened and clipped by the surface.
pub(crate) type Painter<'a> = &'a dyn Fn(&ID2D1RenderTarget) -> windows::core::Result<()>;

/// Clear ignores the transform, so clip to our atlas rectangle for every painter.
fn paint_clipped(rt: &ID2D1RenderTarget, width: f32, height: f32, paint: Painter) -> windows::core::Result<()> {
    // SAFETY: the caller bound a live target; its current transform contains the atlas offset.
    unsafe {
        rt.PushAxisAlignedClip(&rect(0.0, 0.0, width, height), D2D1_ANTIALIAS_MODE_ALIASED);
        let painted = paint(rt);
        rt.PopAxisAlignedClip();
        painted
    }
}

/// Layered targets own their drawing session. Composition's BeginDraw already opened the D2D session.
fn paint_frame(rt: &ID2D1RenderTarget, width: f32, height: f32, paint: Painter) -> windows::core::Result<()> {
    // SAFETY: the caller bound a live target; EndDraw balances BeginDraw even after a paint error.
    unsafe {
        rt.BeginDraw();
        let painted = paint_clipped(rt, width, height, paint);
        let ended = rt.EndDraw(None, None);
        painted.and(ended)
    }
}

/// DirectWrite applies the brush only to new UTF-16 spans, preserving the opacity of the visible prefix.
fn text_effects(rt: &ID2D1RenderTarget, layout: &IDWriteTextLayout, range: (u32, u32),
    ink: Rgba, fades: &[crate::text_fade::Range]) -> windows::core::Result<()> {
    for fade in fades {
        let start = fade.start.max(range.0);
        let end = (fade.start + fade.len).min(range.0 + range.1);
        if start < end {
            // SAFETY: the layout retains its brush until it is dropped after painting; indices are clipped to it.
            unsafe {
                let brush = rt.CreateSolidColorBrush(&color(ink.with_alpha(ink.a * fade.opacity)), None)?;
                layout.SetDrawingEffect(&brush, DWRITE_TEXT_RANGE { startPosition: start - range.0, length: end - start })?;
            }
        }
    }
    Ok(())
}

/// A rounded panel at (`l`, `t`, `r`, `b`): the shadow `shadow` px wide and `offset` px down, the border `border` px
/// wide, the background. Between BeginDraw and EndDraw.
#[allow(clippy::too_many_arguments)] // the panel's measured edges and widths, each separate
unsafe fn panel_shape(
    rt: &ID2D1RenderTarget,
    (l, t, r, b): (f32, f32, f32, f32),
    (shadow, offset): (i32, i32),
    border: f32,
    corner: f32,
    shadow_color: Rgba,
    border_color: Rgba,
    background: Rgba,
) -> windows::core::Result<()> {
    // SAFETY: the caller is between BeginDraw and EndDraw on a bound target; brushes are created on it.
    unsafe {
        if shadow > 0 {
            let layer = shadow_color.with_alpha(shadow_color.a / shadow as f32);
            let brush = rt.CreateSolidColorBrush(&color(layer), None)?;
            for i in 1..=shadow {
                let g = i as f32;
                rt.FillRoundedRectangle(&rounded(l - g, t - g + offset as f32, r + g, b + g + offset as f32, corner + g), &brush);
            }
        }
        let edge = rt.CreateSolidColorBrush(&color(border_color), None)?;
        let fill = rt.CreateSolidColorBrush(&color(background), None)?;
        // A translucent panel replaces the pixels under it instead of blending over them: the shadow
        // rings drawn above reach under the panel and would darken it, and the border would show under the tint.
        let copy = (background.a < 1.0 || border_color.a < 1.0).then(|| rt.cast::<ID2D1DeviceContext>().ok()).flatten();
        if let Some(dc) = &copy {
            dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
        }
        rt.FillRoundedRectangle(&rounded(l, t, r, b, corner), &edge);
        rt.FillRoundedRectangle(&rounded(l + border, t + border, r - border, b - border, corner - border), &fill);
        if let Some(dc) = &copy {
            dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
        }
    }
    Ok(())
}

/// Preserve DComp's atlas translation and restore it before any later painting.
pub(crate) fn draw_text_scaled(rt:&ID2D1RenderTarget,layout:&IDWriteTextLayout,origin:(f32,f32),ink:&ID2D1SolidColorBrush,scale:f32) {
    // SAFETY: live target/layout/brush; the exact previous transform is restored.
    unsafe {
        if scale==1.0 {
            rt.DrawTextLayout(windows_numerics::Vector2{X:origin.0,Y:origin.1},layout,ink,D2D1_DRAW_TEXT_OPTIONS_NONE);
            return;
        }
        let mut base=windows_numerics::Matrix3x2::default();rt.GetTransform(&mut base);
        let m=crate::geometry::text_width_transform([base.M11,base.M12,base.M21,base.M22,base.M31,base.M32],origin.0,scale);
        rt.SetTransform(&windows_numerics::Matrix3x2{M11:m[0],M12:m[1],M21:m[2],M22:m[3],M31:m[4],M32:m[5]});
        rt.DrawTextLayout(windows_numerics::Vector2{X:origin.0,Y:origin.1},layout,ink,D2D1_DRAW_TEXT_OPTIONS_NONE);
        rt.SetTransform(&base);
    }
}

/// The hint: transparent clear, the mirror panel (shadow, border, background) if any, grayscale-antialiased text.
pub(crate) fn paint(rt: &ID2D1RenderTarget, picture: &Picture) -> windows::core::Result<()> {
    let placed = picture.placed;
    text_effects(rt, picture.layout, picture.text_range, picture.ink, picture.fades)?;
    for (layout, _, start, len) in picture.lines {
        text_effects(rt, layout, (*start, *len), picture.ink, picture.fades)?;
    }
    // SAFETY: the target is bound to a live surface by the caller; brushes are created on it and live through
    // EndDraw; the layout outlives the draw call.
    unsafe {
        let ink = rt.CreateSolidColorBrush(&color(picture.ink), None)?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
        if let (Some(panel), Some(p)) = (&picture.panel, placed.panel) {
            let l = placed.shadow.0 as f32;
            let t = panel.theme;
            panel_shape(
                rt,
                (l, l, l + p.w as f32, l + p.h as f32),
                placed.shadow,
                placed.border as f32,
                panel.corner,
                t.shadow,
                t.panel_border,
                t.panel_background,
            )?;
        }
        for &(fill, (l, t, r, b, corner)) in picture.plates {
            let brush = rt.CreateSolidColorBrush(&color(fill), None)?;
            rt.FillRoundedRectangle(&rounded(l, t, r, b, corner), &brush);
        }
        if picture.lines.is_empty() {
            draw_text_scaled(rt,picture.layout,placed.text_origin,&ink,picture.width_scale);
        }
        for (layout, (x, y), _, _) in picture.lines {
            draw_text_scaled(rt,layout,(*x,*y),&ink,picture.width_scale);
        }
        Ok(())
    }
}

/// One laid-out cell of a list item and its first baseline from the layout top.
pub(crate) struct Cell<'a> {
    pub layout: &'a IDWriteTextLayout,
    pub baseline: f32,
}

/// What one list frame shows.
pub(crate) struct ListPicture<'a> {
    pub placed: &'a ListPlaced,
    /// Lead (number or emoji) and text of every item.
    pub items: &'a [(Cell<'a>, Cell<'a>)],
    pub emoji: bool,
    pub selected: Option<usize>,
    pub theme: &'a Theme,
    pub corner: f32,
    pub item_corner: f32,
    /// Per item: the WritePilot mark in place of the text (place 0 of the strip), and the text is an emoji drawn in
    /// colour (place 4).
    pub marks: &'a [bool],
    pub emoji_main: &'a [bool],
    /// Side of the mark, pixels.
    pub mark_side: f32,
    pub look: &'a Look,
}

/// The list: transparent clear, the panel, the marked item's background, every item's lead and text on the item's
/// baseline. Emoji are drawn with their colour glyphs.
pub(crate) fn paint_list(rt: &ID2D1RenderTarget, picture: &ListPicture) -> windows::core::Result<()> {
    let placed = picture.placed;
    let theme = picture.theme;
    // SAFETY: as in `paint`.
    unsafe {
        let text = rt.CreateSolidColorBrush(&color(theme.list_text), None)?;
        let secondary = rt.CreateSolidColorBrush(&color(theme.list_secondary), None)?;
        let marked = rt.CreateSolidColorBrush(&color(theme.list_selected_background), None)?;
        let marked_text = rt.CreateSolidColorBrush(&color(theme.list_selected_text), None)?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
        let s = placed.shadow.0 as f32;
        let p = placed.panel;
        panel_shape(
            rt,
            (s, s, s + p.w as f32, s + p.h as f32),
            placed.shadow,
            placed.border as f32,
            picture.corner,
            theme.shadow,
            theme.list_border,
            theme.list_background,
        )?;
        if !placed.separators.is_empty() {
            // the strip's thin lines between places, in the border's tone, inside the item height; none at the edges of
            // the marked place
            let line = rt.CreateSolidColorBrush(&color(theme.list_border), None)?;
            let b = placed.border as f32;
            for (x, item) in crate::geometry::strip_separators(placed, picture.selected).into_iter().zip(&placed.items) {
                let inset = item.h as f32 * 0.2;
                rt.FillRectangle(&rect(x - b / 2.0, item.y as f32 + inset, x + b / 2.0, (item.y + item.h) as f32 - inset), &line);
            }
        }
        for (i, (item, (lead, main))) in placed.items.iter().zip(picture.items).enumerate() {
            let selected = picture.selected == Some(i);
            let (lead_x, main_x) = placed.columns.get(i).copied().unwrap_or((placed.lead_x, placed.main_x));
            if selected {
                let (l, t) = (item.x as f32, item.y as f32);
                marked_rect(rt, (l, t, l + item.w as f32, t + item.h as f32), picture.item_corner, &marked);
            }
            let baseline = item.y as f32 + placed.baseline;
            let main_brush = if selected { &marked_text } else { &text };
            let (lead_brush, lead_options) = if picture.emoji {
                (main_brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT)
            } else {
                (&secondary, D2D1_DRAW_TEXT_OPTIONS_NONE)
            };
            let main_brush = if picture.emoji { &secondary } else { main_brush };
            rt.DrawTextLayout(
                windows_numerics::Vector2 { X: lead_x, Y: baseline - lead.baseline },
                lead.layout,
                lead_brush,
                lead_options,
            );
            if picture.marks.get(i).copied().unwrap_or(false) {
                let side = picture.mark_side;
                let mark = rt.CreateSolidColorBrush(&color(theme.icon_mark), None)?;
                let ghost = rt.CreateSolidColorBrush(&color(theme.icon_mark.with_alpha(picture.look.icon_ghost_alpha)), None)?;
                paint_mark(rt, main_x, item.y as f32 + (item.h as f32 - side) / 2.0, side, &mark, &ghost, &picture.look.icon_mark);
                continue;
            }
            let main_options = if picture.emoji_main.get(i).copied().unwrap_or(false) {
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT
            } else {
                D2D1_DRAW_TEXT_OPTIONS_NONE
            };
            rt.DrawTextLayout(
                windows_numerics::Vector2 { X: main_x, Y: baseline - main.baseline },
                main.layout,
                main_brush,
                main_options,
            );
        }
        Ok(())
    }
}

/// The marked item's background.
unsafe fn marked_rect(rt: &ID2D1RenderTarget, (l, t, r, b): (f32, f32, f32, f32), corner: f32, brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush) {
    // SAFETY: between BeginDraw and EndDraw on a bound target, with a brush made on it.
    unsafe { rt.FillRoundedRectangle(&rounded(l, t, r, b, corner), brush) };
}

/// The field icon: a rounded square with the neutral mark of `Look::icon_mark`. `size` is the side in pixels.
pub(crate) fn paint_icon(rt: &ID2D1RenderTarget, size: f32, border: f32, corner: f32, theme: &Theme, look: &Look) -> windows::core::Result<()> {
    let s = size;
    // SAFETY: as in `paint`: a bound target, brushes created on it, used before EndDraw.
    unsafe {
        let bg = rt.CreateSolidColorBrush(&color(theme.icon_background), None)?;
        let edge = rt.CreateSolidColorBrush(&color(theme.icon_border), None)?;
        let mark = rt.CreateSolidColorBrush(&color(theme.icon_mark), None)?;
        let ghost = rt.CreateSolidColorBrush(&color(theme.icon_mark.with_alpha(look.icon_ghost_alpha)), None)?;
        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
        rt.FillRoundedRectangle(&rounded(0.0, 0.0, s, s, corner), &edge);
        rt.FillRoundedRectangle(&rounded(border, border, s - border, s - border, corner - border), &bg);
        paint_mark(rt, 0.0, 0.0, s, &mark, &ghost, &look.icon_mark);
        Ok(())
    }
}

/// The WritePilot mark of `Look::icon_mark` in the square of side `s` at `x`, `y`: the field icon draws it on its
/// plate, place 0 of the strip without one.
fn paint_mark(rt: &ID2D1RenderTarget, x: f32, y: f32, s: f32, mark: &ID2D1SolidColorBrush, ghost: &ID2D1SolidColorBrush, m: &IconMark) {
    let bar = (s * m.bar_thickness).max(1.0);
    let mid = y + s * 0.5;
    let radius = bar / 2.0;
    let caret = (s * m.caret_width).max(1.0);
    // SAFETY: between BeginDraw and EndDraw on a bound target, with brushes made on it.
    unsafe {
        rt.FillRoundedRectangle(&rounded(x + s * m.typed_left, mid - bar / 2.0, x + s * m.typed_right, mid + bar / 2.0, radius), mark);
        rt.FillRectangle(&rect(x + s * m.caret_left, y + s * m.caret_top, x + s * m.caret_left + caret, y + s * m.caret_bottom), mark);
        rt.FillRoundedRectangle(&rounded(x + s * m.ghost_left, mid - bar / 2.0, x + s * m.ghost_right, mid + bar / 2.0, radius), ghost);
    }
}

pub(crate) struct DComp {
    d3d: ID3D11Device,
    device: CompositionGraphicsDevice,
    _target: DesktopWindowTarget,
    pub(super) compositor: Compositor,
    /// Text and backdrop share one tree, transaction and opacity animation.
    pub(super) root: ContainerVisual,
    /// Unsupported host backdrop remains optional; text rendering continues on Windows 10.
    pub(super) backdrop_unavailable: Option<String>,
    visual: SpriteVisual,
    canvas: Option<CompositionDrawingSurface>,
    size: (u32, u32),
    /// The Direct3D device is WARP (no hardware device could be created).
    pub warp: bool,
}

/// A nested dispatcher pump must leave application commands and timers to the outer overlay loop:
/// processing one here would reenter State while a frame is being drawn. Restore them even on errors.
#[derive(Default)]
struct DeferredMessages(Vec<MSG>);

impl Drop for DeferredMessages {
    fn drop(&mut self) {
        // SAFETY: these messages came from this thread's queue. Only their original recipients handle them.
        unsafe {
            for message in &self.0 {
                let _ = if message.hwnd.is_invalid() {
                    PostThreadMessageW(GetCurrentThreadId(), message.message, message.wParam, message.lParam)
                } else {
                    PostMessageW(Some(message.hwnd), message.message, message.wParam, message.lParam)
                };
            }
        }
    }
}

fn defer_during_commit(message: &MSG) -> bool {
    message.hwnd.is_invalid() || (message.message == WM_TIMER
        && [super::CHECK_TIMER, super::FADE_TIMER, super::TEXT_FADE_TIMER].contains(&message.wParam.0))
}

/// A WinRT commit is asynchronous and needs the owning DispatcherQueue. A blocking get/join on this
/// STA would deadlock; returning after merely requesting it would acknowledge a frame before publication.
fn commit(compositor: &Compositor) -> windows::core::Result<()> {
    let action = compositor.RequestCommitAsync()?;
    let mut deferred = DeferredMessages::default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    // AsyncStatus::Started is zero. Status comes from windows-future through the windows projection.
    while action.Status()?.0 == 0 {
        if std::time::Instant::now() >= deadline {
            return Err(windows::core::Error::from_hresult(HRESULT::from_win32(ERROR_TIMEOUT.0)));
        }
        // Bound every drain so a flood of unrelated window messages cannot starve completion/timeout.
        for _ in 0..64 {
            let mut message = MSG::default();
            // SAFETY: this thread owns the overlay windows and the compositor's dispatcher window.
            if !unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                break;
            }
            if defer_during_commit(&message) {
                deferred.0.push(message);
            } else {
                // SAFETY: overlay window procedures do not access State. Dispatcher messages advance
                // the commit; application commands/timers remain deferred to the outer loop.
                unsafe {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
        if action.Status()?.0 == 0 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    action.GetResults()
}

fn d3d_device(kind: D3D_DRIVER_TYPE) -> windows::core::Result<ID3D11Device> {
    let mut d3d = None;
    // SAFETY: output slot is a valid local; no adapter, no software module.
    unsafe {
        D3D11CreateDevice(
            None,
            kind,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut d3d),
            None,
            None,
        )?
    };
    d3d.ok_or_else(windows::core::Error::empty)
}

/// A hardware Direct3D 11 device can be created now.
pub(crate) fn hardware_available() -> bool {
    d3d_device(D3D_DRIVER_TYPE_HARDWARE).is_ok()
}

impl DComp {
    /// Hardware Direct3D 11 device, WARP if there is none (also during an adapter restart) and `allow_warp`.
    pub fn create(hwnd: HWND, allow_warp: bool) -> Step<DComp> {
        let (d3d, warp) = match d3d_device(D3D_DRIVER_TYPE_HARDWARE) {
            Ok(d) => (d, false),
            Err(e) if !allow_warp => return Err(("D3D11CreateDevice", e)),
            Err(_) => (at("D3D11CreateDevice", d3d_device(D3D_DRIVER_TYPE_WARP))?, true),
        };
        at("DispatcherQueue", super::backdrop::ensure_queue())?;
        let backdrop_unavailable = super::backdrop::enable_host(hwnd).err()
            .map(|e| format!("enable host backdrop: 0x{:08X} {}", e.code().0 as u32, e.message()));
        let compositor = at("Compositor", Compositor::new())?;
        // SAFETY: live devices and our HWND; all composition objects stay on the overlay thread.
        unsafe {
            let dxgi: IDXGIDevice = at("IDXGIDevice", d3d.cast())?;
            let d2d = at("D2D1CreateDevice", D2D1CreateDevice(&dxgi, None))?;
            let interop: ICompositorInterop = at("ICompositorInterop", compositor.cast())?;
            let device = at("CreateGraphicsDevice", interop.CreateGraphicsDevice(&d2d))?;
            let desktop: ICompositorDesktopInterop = at("ICompositorDesktopInterop", compositor.cast())?;
            let target = at("CreateDesktopWindowTarget", desktop.CreateDesktopWindowTarget(hwnd, true))?;
            let root = at("CreateContainerVisual", compositor.CreateContainerVisual())?;
            let visual = at("CreateSpriteVisual", compositor.CreateSpriteVisual())?;
            at("SetOpacity", root.SetOpacity(0.0))?;
            at("Children", root.Children())?.InsertAtTop(&visual).map_err(|e| ("InsertAtTop", e))?;
            at("SetRoot", target.SetRoot(&root))?;
            at("Commit", commit(&compositor))?;
            Ok(DComp { d3d, device, _target: target, compositor, root, backdrop_unavailable, visual, canvas: None, size: (0, 0), warp })
        }
    }

    /// One opacity animation for the picture and its blur; no picture redraw.
    pub fn fade(&self, fade: crate::geometry::Fade) -> Step<()> {
        let opacity = HSTRING::from("Opacity");
        at("StopAnimation", self.root.StopAnimation(&opacity))?;
        at("SetOpacity", self.root.SetOpacity(fade.to))?;
        if fade.secs > 0.0 {
            let animation = at("CreateScalarKeyFrameAnimation", self.compositor.CreateScalarKeyFrameAnimation())?;
            // Degree-elevated quadratic: x(t)=t, y(t)=2t-t², exactly the existing Fade curve.
            let easing = at("CreateCubicBezierEasingFunction", self.compositor.CreateCubicBezierEasingFunction(
                Vector2 { X: 1.0 / 3.0, Y: 2.0 / 3.0 }, Vector2 { X: 2.0 / 3.0, Y: 1.0 }))?;
            at("InsertKeyFrame", animation.InsertKeyFrame(0.0, fade.from))?;
            at("InsertKeyFrameWithEasingFunction", animation.InsertKeyFrameWithEasingFunction(1.0, fade.to, &easing))?;
            at("SetDuration", animation.SetDuration(TimeSpan { Duration: (fade.secs as f64 * 10_000_000.0) as i64 }))?;
            at("SetStopBehavior", animation.SetStopBehavior(AnimationStopBehavior::SetToFinalValue))?;
            at("StartAnimation", self.root.StartAnimation(&opacity, &animation))?;
        }
        at("Commit", commit(&self.compositor))
    }

    /// `S_OK` while the Direct3D device is alive; the removal reason after it is lost.
    pub fn removed_reason(&self) -> HRESULT {
        // SAFETY: plain query on a live device.
        unsafe { self.d3d.GetDeviceRemovedReason() }.map_or_else(|e| e.code(), |()| HRESULT(0))
    }

    /// Pixels, their position and the backdrop are published by one compositor transaction. The HWND
    /// stays a transparent host; moving it per word would expose old pixels in the new rectangle.
    pub fn frame(&mut self, window: Rect, host: Rect, paint: Painter) -> Step<()> {
        let size = (window.w.max(1) as u32, window.h.max(1) as u32);
        let canvas = if self.size == size { self.canvas.clone() } else { None };
        let canvas = match canvas {
            Some(canvas) => canvas,
            None => at("CreateDrawingSurface", self.device.CreateDrawingSurface(
                Size { Width: size.0 as f32, Height: size.1 as f32 },
                DirectXPixelFormat::B8G8R8A8UIntNormalized, DirectXAlphaMode::Premultiplied))?,
        };
        let interop: ICompositionDrawingSurfaceInterop = at("ICompositionDrawingSurfaceInterop", canvas.cast())?;
        // SAFETY: every successful BeginDraw is balanced by EndDraw, even on a paint error. The D2D
        // context is already in a drawing session and is not retained after the interop EndDraw.
        unsafe {
            let mut offset = POINT::default();
            let ctx: ID2D1DeviceContext = at("BeginDraw", interop.BeginDraw(None, &mut offset))?;
            let painted = (|| {
                ctx.SetDpi(96.0, 96.0);
                ctx.SetTransform(&windows_numerics::Matrix3x2 {
                    M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0,
                    M31: offset.x as f32, M32: offset.y as f32,
                });
                let rt: ID2D1RenderTarget = at("ID2D1RenderTarget", ctx.cast())?;
                at("paint frame", paint_clipped(&rt, size.0 as f32, size.1 as f32, paint))
            })();
            let ended = interop.EndDraw();
            painted?;
            at("EndDraw (composition)", ended)?;
        }
        let brush = at("CreateSurfaceBrushWithSurface", self.compositor.CreateSurfaceBrushWithSurface(&canvas))?;
        at("SetBrush", self.visual.SetBrush(&brush))?;
        at("SetSize", self.visual.SetSize(Vector2 { X: size.0 as f32, Y: size.1 as f32 }))?;
        at("SetOffset", self.visual.SetOffset(Vector3 { X: (window.x - host.x) as f32, Y: (window.y - host.y) as f32, Z: 0.0 }))?;
        at("Commit", commit(&self.compositor))?;
        self.canvas = Some(canvas);
        self.size = size;
        Ok(())
    }
}

/// A DC render target drawing into a 32-bit DIB that `UpdateLayeredWindow` copies with per-pixel alpha.
pub(crate) struct Layered {
    kind: D2D1_RENDER_TARGET_TYPE,
    rt: ID2D1DCRenderTarget,
    dc: HDC,
    bitmap: Option<(HBITMAP, HGDIOBJ)>,
    size: (i32, i32),
}

impl Layered {
    /// `kind`: default (hardware when available) for the hint, software for the icon.
    pub fn create(kind: D2D1_RENDER_TARGET_TYPE) -> Step<Layered> {
        let rt = Layered::target(kind)?;
        // SAFETY: a memory DC compatible with the screen, released in Drop.
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return Err(("CreateCompatibleDC", windows::core::Error::from_thread()));
        }
        Ok(Layered { kind, rt, dc, bitmap: None, size: (0, 0) })
    }

    fn target(kind: D2D1_RENDER_TARGET_TYPE) -> Step<ID2D1DCRenderTarget> {
        // SAFETY: factory and DC render target are created with valid property structs.
        unsafe {
            let factory: ID2D1Factory =
                at("D2D1CreateFactory", D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None))?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: kind,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            at("CreateDCRenderTarget", factory.CreateDCRenderTarget(&props))
        }
    }

    /// A new render target after `D2DERR_RECREATE_TARGET`.
    pub fn recreate(&mut self) -> Step<()> {
        self.rt = Layered::target(self.kind)?;
        Ok(())
    }

    fn bind(&mut self, w: i32, h: i32) -> Step<()> {
        if self.size != (w, h) {
            self.release_bitmap();
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            // SAFETY: a top-down 32-bit DIB for our memory DC; the previous bitmap is restored before deletion.
            let bitmap =
                at("CreateDIBSection", unsafe { CreateDIBSection(Some(self.dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) })?;
            // SAFETY: selecting the new DIB into our memory DC; the old object is kept to restore.
            let old = unsafe { SelectObject(self.dc, HGDIOBJ(bitmap.0)) };
            self.bitmap = Some((bitmap, old));
            self.size = (w, h);
        }
        let area = RECT { left: 0, top: 0, right: w, bottom: h };
        // SAFETY: the DC holds a DIB of exactly `area`.
        at("BindDC", unsafe { self.rt.BindDC(self.dc, &area) })
    }

    fn update(&self, hwnd: HWND, x: i32, y: i32, w: i32, h: i32) -> Step<()> {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // SAFETY: copies our DIB with per-pixel alpha to a window owned by this thread.
        at("UpdateLayeredWindow", unsafe {
            UpdateLayeredWindow(
                hwnd,
                None,
                Some(&POINT { x, y }),
                Some(&SIZE { cx: w, cy: h }),
                Some(self.dc),
                Some(&POINT { x: 0, y: 0 }),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        })
    }

    /// One frame drawn by `paint`, put on screen at `r`.
    pub fn frame(&mut self, hwnd: HWND, r: Rect, paint: Painter) -> Step<()> {
        self.bind(r.w.max(1), r.h.max(1))?;
        let rt: ID2D1RenderTarget = self.rt.cast().map_err(|e| ("ID2D1RenderTarget", e))?;
        at("paint frame", paint_frame(&rt, r.w.max(1) as f32, r.h.max(1) as f32, paint))?;
        self.update(hwnd, r.x, r.y, r.w.max(1), r.h.max(1))
    }

    pub fn icon(&mut self, hwnd: HWND, r: Rect, border: f32, corner: f32, theme: &Theme, look: &Look) -> Step<()> {
        self.frame(hwnd, r, &|rt| paint_icon(rt, r.w as f32, border, corner, theme, look))
    }

    fn release_bitmap(&mut self) {
        if let Some((bitmap, old)) = self.bitmap.take() {
            // SAFETY: restores the DC's original bitmap before deleting the DIB we created.
            unsafe {
                SelectObject(self.dc, old);
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
            }
        }
    }
}

impl Drop for Layered {
    fn drop(&mut self) {
        self.release_bitmap();
        // SAFETY: the memory DC was created by CreateCompatibleDC and is deleted once.
        let _ = unsafe { DeleteDC(self.dc) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::{Direct2D::D2D1_RENDER_TARGET_TYPE_SOFTWARE, Gdi::GetPixel};

    #[test]
    fn condensed_text_preserves_atlas_offset_and_restores_target_transform() {
        let mut fonts = super::super::text::Fonts::new().unwrap();
        let face = super::super::text::Face { family: "Segoe UI".into(), size_px: 32.0, weight: 400, italic: false };
        let laid = fonts.lay("MMMM text", &face, None).unwrap();
        let mut surface = Layered::create(D2D1_RENDER_TARGET_TYPE_SOFTWARE).unwrap();
        surface.bind(220, 80).unwrap();
        let rt: ID2D1RenderTarget = surface.rt.cast().unwrap();
        let base = windows_numerics::Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 9.0, M32: 7.0 };
        let origin = windows_numerics::Vector2 { X: 11.0, Y: 13.0 };
        // A memory DC only: the independently specified matrix represents half-width text
        // around x=11, followed by the (9,7) atlas translation. No desktop is captured.
        unsafe {
            let brush = rt.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None).unwrap();
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let mut samples = Vec::new();
            for manual in [false, true] {
                rt.SetTransform(&base);
                rt.BeginDraw();
                rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }));
                if manual {
                    rt.SetTransform(&windows_numerics::Matrix3x2 { M11: 0.5, M12: 0.0, M21: 0.0, M22: 1.0, M31: 14.5, M32: 7.0 });
                    rt.DrawTextLayout(origin, &laid.layout, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                    rt.SetTransform(&base);
                } else {
                    draw_text_scaled(&rt, &laid.layout, (origin.X, origin.Y), &brush, 0.5);
                    let mut restored = windows_numerics::Matrix3x2::default();
                    rt.GetTransform(&mut restored);
                    assert_eq!([restored.M11, restored.M12, restored.M21, restored.M22, restored.M31, restored.M32],
                        [1.0, 0.0, 0.0, 1.0, 9.0, 7.0]);
                }
                rt.EndDraw(None, None).unwrap();
                let mut pixels = Vec::new();
                for y in 0..80 { for x in 0..220 { pixels.push(GetPixel(surface.dc, x, y)); } }
                samples.push(pixels);
            }
            assert!(samples[0].iter().filter(|p| p.0 != 0).count() > 100, "positive control: text really drawn");
            assert_eq!(samples[0], samples[1], "atlas and text origins must both survive condensation");
        }
    }

    #[test]
    fn clear_stays_inside_the_translated_composition_rectangle() {
        let mut surface = Layered::create(D2D1_RENDER_TARGET_TYPE_SOFTWARE).unwrap();
        surface.bind(32, 32).unwrap();
        let rt: ID2D1RenderTarget = surface.rt.cast().unwrap();
        let blue = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
        let red = D2D1_COLOR_F { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
        let translated = windows_numerics::Matrix3x2 {
            M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 9.0, M32: 7.0,
        };
        // This memory DC has no window and never reads or changes the user's desktop.
        unsafe {
            rt.SetTransform(&translated);
            rt.BeginDraw();
            rt.Clear(Some(&red));
            rt.EndDraw(None, None).unwrap();
            assert_eq!(GetPixel(surface.dc, 0, 0), COLORREF(0x0000ff),
                "negative control: a translated Clear without a clip touches outside the update rectangle");
            rt.SetTransform(&windows_numerics::Matrix3x2 {
                M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 0.0, M32: 0.0,
            });
            paint_frame(&rt, 32.0, 32.0, &|rt| { rt.Clear(Some(&blue)); Ok(()) }).unwrap();
            rt.SetTransform(&translated);
            paint_frame(&rt, 10.0, 11.0, &|rt| { rt.Clear(Some(&red)); Ok(()) }).unwrap();
            for y in 0..32 {
                for x in 0..32 {
                    let inside = (9..19).contains(&x) && (7..18).contains(&y);
                    assert_eq!(GetPixel(surface.dc, x, y), COLORREF(if inside { 0x0000ff } else { 0xff0000 }),
                        "pixel {x},{y}: only the translated update rectangle may be changed");
                }
            }
        }
    }
}
