//! The planned area of the screen into memory: enlarged with `HALFTONE`, masks painted black. Nothing is written to
//! disk.

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BLACK_BRUSH, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, FillRect, GdiFlush, GetDC, GetStockObject, HALFTONE, HBITMAP, HBRUSH, HDC, HGDIOBJ, ROP_CODE, ReleaseDC, SRCCOPY,
    SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt,
};
use windows::core::{Error, HRESULT, Result};
use writepilot_core::screen::CapturePlan;

/// A picture in memory: `width` × `height` pixels, 4 bytes each (blue, green, red, alpha = 255), rows top to bottom.
pub struct Frame {
    pub width: i32,
    pub height: i32,
    pub bgra: Vec<u8>,
}

impl std::fmt::Debug for Frame {
    // the pixels are the user's screen: never printed
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Frame {{ width: {}, height: {} }}", self.width, self.height)
    }
}

pub(crate) fn fail(message: &str) -> Error {
    Error::new(HRESULT(0x8000_4005_u32 as i32), message)
}

struct ScreenDc(HDC);
impl Drop for ScreenDc {
    fn drop(&mut self) { if !self.0.is_invalid() { unsafe { ReleaseDC(None, self.0); } } }
}

/// Every error/unwind path returns the owned memory DC and bitmap. Delete the DC
/// before the bitmap, so a failed restoration cannot leave that bitmap selected.
struct MemoryDc {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
}
impl Drop for MemoryDc {
    fn drop(&mut self) {
        unsafe {
            if !self.previous.is_invalid() { SelectObject(self.dc, self.previous); }
            let _ = DeleteDC(self.dc);
            if !self.bitmap.is_invalid() { let _ = DeleteObject(self.bitmap.into()); }
        }
    }
}

/// The raster operation of the screen copy: a plain copy, without `CAPTUREBLT`. With that flag Windows takes the mouse
/// pointer off the screen for the time of every copy, which the user sees as a blinking pointer (measured: one pointer
/// hide per copy with the flag, none without it). The desktop is composed, so layered windows are in the copy without
/// the flag as well.
pub(crate) const SCREEN_COPY: ROP_CODE = SRCCOPY;

/// The planned area of the screen ([`CapturePlan::area`], physical screen pixels) enlarged `plan.scale` times, masks
/// painted black. The process must be Per-Monitor-V2 DPI aware.
pub fn capture(plan: &CapturePlan) -> Result<Frame> {
    // SAFETY: the screen DC is taken here and released below on every path.
    let screen = ScreenDc(unsafe { GetDC(None) });
    if screen.0.is_invalid() {
        return Err(fail("GetDC(NULL) failed"));
    }
    stretch(screen.0, plan.area.x, plan.area.y, plan)
}

/// `plan.area.w` × `plan.area.h` pixels of `src` from (`x`, `y`) enlarged `plan.scale` times into a 32-bit DIB with
/// `HALFTONE`, the masks painted black, copied out; the DIB is deleted before returning.
pub(crate) fn stretch(src: HDC, x: i32, y: i32, plan: &CapturePlan) -> Result<Frame> {
    let scale = plan.scale.max(1) as i32;
    let (w, h) = (plan.area.w * scale, plan.area.h * scale);
    if w <= 0 || h <= 0 {
        return Err(fail("empty capture area"));
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down rows
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: a memory DC compatible with `src`; deleted below.
    let mem = unsafe { CreateCompatibleDC(Some(src)) };
    if mem.is_invalid() {
        return Err(fail("CreateCompatibleDC failed"));
    }
    let mut memory = MemoryDc { dc: mem, bitmap: HBITMAP::default(), previous: HGDIOBJ::default() };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `info` describes a 32-bit top-down DIB; `bits` receives the pointer to its pixels, valid while the DIB
    // lives.
    memory.bitmap = unsafe { CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0) }?;
    if memory.bitmap.is_invalid() || bits.is_null() { return Err(fail("CreateDIBSection failed")); }
    // SAFETY: GDI calls on the live DCs and DIB created above; the pixel slice is read only after GdiFlush, while the
    // DIB is still selected and alive, and covers exactly w * h 32-bit pixels; everything is released before return.
    unsafe {
        memory.previous = SelectObject(mem, memory.bitmap.into());
        // The pinned HGDIOBJ::is_invalid rejects both NULL and HGDI_ERROR.
        let prepared = !memory.previous.is_invalid() && SetStretchBltMode(mem, HALFTONE) != 0
            && SetBrushOrgEx(mem, 0, 0, None).as_bool();
        let black = HBRUSH(GetStockObject(BLACK_BRUSH).0);
        crate::capture_proof::complete(prepared,
            || StretchBlt(mem, 0, 0, w, h, Some(src), x, y, plan.area.w, plan.area.h, SCREEN_COPY).as_bool(),
            plan.masks.len(), |index| {
                let m = &plan.masks[index];
                let r = RECT { left: m.x * scale, top: m.y * scale, right: m.right() * scale, bottom: m.bottom() * scale };
                FillRect(mem, &r, black) != 0
            }, || GdiFlush().as_bool(), || {
                let mut bgra = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
                // GDI leaves alpha 0; the recognizer takes premultiplied pixels, where 0 would be transparent
                for p in bgra.chunks_exact_mut(4) { p[3] = 255; }
                Frame { width: w, height: h, bgra }
            }).ok_or_else(|| fail("screen copy, privacy mask or GDI flush was not confirmed"))
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Gdi::{CAPTUREBLT, SRCCOPY};

    /// `CAPTUREBLT` makes Windows hide the mouse pointer for every screen copy.
    #[test]
    fn the_screen_copy_does_not_take_the_pointer_off_the_screen() {
        assert_eq!(super::SCREEN_COPY.0 & CAPTUREBLT.0, 0);
        assert_eq!(super::SCREEN_COPY, SRCCOPY);
    }
}
