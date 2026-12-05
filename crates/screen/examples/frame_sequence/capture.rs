use super::contracts::{Buffer, Config, Meta, Rect, append_rows};
use std::{
    fs,
    io::{BufWriter, Write},
    path::{Component, Prefix},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HMODULE, HWND, POINT, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Dxgi::{Common::*, *},
            Gdi::ClientToScreen,
        },
        System::{
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
        },
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                SetThreadDpiAwarenessContext,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{Interface, PWSTR},
};

type Result<T> = std::result::Result<T, Failure>;

#[derive(Clone, Copy)]
struct Failure {
    reason: &'static str,
    hresult: i32,
}

fn fail(reason: &'static str) -> Failure {
    Failure { reason, hresult: 0 }
}
fn at<T>(reason: &'static str, result: windows::core::Result<T>) -> Result<T> {
    result.map_err(|error| Failure {
        reason,
        hresult: error.code().0,
    })
}
fn qpc() -> Result<i64> {
    let mut value = 0;
    // SAFETY: writes into a live local integer.
    unsafe {
        at("qpc_failed", QueryPerformanceCounter(&mut value))?;
    }
    Ok(value)
}

struct Process(HANDLE);
impl Drop for Process {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
struct Dpi(DPI_AWARENESS_CONTEXT);
impl Drop for Dpi {
    fn drop(&mut self) {
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}

fn rect(r: RECT) -> Result<Rect> {
    let r = Rect {
        x: r.left,
        y: r.top,
        w: r.right
            .checked_sub(r.left)
            .ok_or(fail("invalid_geometry"))?,
        h: r.bottom
            .checked_sub(r.top)
            .ok_or(fail("invalid_geometry"))?,
    };
    if !r.valid() {
        return Err(fail("invalid_geometry"));
    }
    Ok(r)
}

struct Scope {
    hwnd: HWND,
    pid: u32,
    process: Process,
    window: Rect,
    client: Rect,
    crop: Rect,
}

impl Scope {
    fn pin(config: &Config) -> Result<Self> {
        let hwnd = HWND(config.window as *mut _);
        // SAFETY: all HWND queries are fallible OS calls; no target text is read.
        unsafe {
            let process = Process(at(
                "process_open_failed",
                OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, config.pid),
            )?);
            let mut path = vec![0u16; 32768];
            let mut length = path.len() as u32;
            at(
                "process_identity_failed",
                QueryFullProcessImageNameW(
                    process.0,
                    PROCESS_NAME_WIN32,
                    PWSTR(path.as_mut_ptr()),
                    &mut length,
                ),
            )?;
            let name = String::from_utf16_lossy(&path[..length as usize]);
            let filename = name.rsplit(['\\', '/']).next().unwrap_or("");
            if !["telegram.exe", "chatgpt.exe", "gemini.exe"]
                .iter()
                .any(|name| filename.eq_ignore_ascii_case(name))
            {
                return Err(fail("process_not_allowlisted"));
            }
            if GetAncestor(hwnd, GA_ROOT) != hwnd
                || GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32
                    & (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0)
                    != 0
            {
                return Err(fail("target_must_be_opaque_app_root"));
            }
            let (window, client) = Self::geometry(hwnd)?;
            if !client.contains(config.rect) {
                return Err(fail("crop_outside_client"));
            }
            let scope = Self {
                hwnd,
                pid: config.pid,
                process,
                window,
                client,
                crop: config.rect,
            };
            scope.check()?;
            Ok(scope)
        }
    }

    fn geometry(hwnd: HWND) -> Result<(Rect, Rect)> {
        let mut window = RECT::default();
        let mut client = RECT::default();
        let mut origin = POINT::default();
        unsafe {
            at("window_geometry_failed", GetWindowRect(hwnd, &mut window))?;
            at("client_geometry_failed", GetClientRect(hwnd, &mut client))?;
            if !ClientToScreen(hwnd, &mut origin).as_bool() {
                return Err(fail("client_origin_failed"));
            }
        }
        let mut client = rect(client)?;
        client.x = origin.x;
        client.y = origin.y;
        if !client.valid() {
            return Err(fail("invalid_geometry"));
        }
        Ok((rect(window)?, client))
    }

    fn check(&self) -> Result<()> {
        unsafe {
            if GetForegroundWindow() != self.hwnd {
                return Err(fail("foreground_changed"));
            }
            let mut pid = 0;
            if GetWindowThreadProcessId(self.hwnd, Some(&mut pid)) == 0 || pid != self.pid {
                return Err(fail("window_process_changed"));
            }
            let mut exit = 0;
            at(
                "process_check_failed",
                GetExitCodeProcess(self.process.0, &mut exit),
            )?;
            if exit != 259 {
                return Err(fail("process_exited"));
            }
            if !IsWindowVisible(self.hwnd).as_bool() || IsIconic(self.hwnd).as_bool() {
                return Err(fail("window_not_visible"));
            }
            if GetAncestor(self.hwnd, GA_ROOT) != self.hwnd
                || GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32
                    & (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0)
                    != 0
            {
                return Err(fail("target_style_changed"));
            }
        }
        let (window, client) = Self::geometry(self.hwnd)?;
        if window != self.window || client != self.client || !client.contains(self.crop) {
            return Err(fail("pinned_geometry_changed"));
        }
        Ok(())
    }
}

struct Duplication {
    output: IDXGIOutput,
    bounds: Rect,
    duplication: IDXGIOutputDuplication,
    context: ID3D11DeviceContext,
    staging: ID3D11Texture2D,
    crop_box: D3D11_BOX,
}

impl Duplication {
    fn new(crop: Rect) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory1 = at("dxgi_factory_failed", CreateDXGIFactory1())?;
            let mut adapter_index = 0;
            loop {
                let adapter = match factory.EnumAdapters1(adapter_index) {
                    Ok(adapter) => adapter,
                    Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(error) => return at("adapter_enumeration_failed", Err(error)),
                };
                adapter_index += 1;
                let mut output_index = 0;
                loop {
                    let output = match adapter.EnumOutputs(output_index) {
                        Ok(output) => output,
                        Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                        Err(error) => return at("output_enumeration_failed", Err(error)),
                    };
                    output_index += 1;
                    let description = at("output_description_failed", output.GetDesc())?;
                    if !description.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let bounds = rect(description.DesktopCoordinates)?;
                    if !bounds.contains(crop) {
                        continue;
                    }
                    if bounds == crop {
                        return Err(fail("whole_output_crop_forbidden"));
                    }
                    if description.Rotation != DXGI_MODE_ROTATION_IDENTITY {
                        return Err(fail("rotated_output_unsupported"));
                    }
                    let mut device = None;
                    let mut context = None;
                    at(
                        "d3d_device_failed",
                        D3D11CreateDevice(
                            &adapter,
                            D3D_DRIVER_TYPE_UNKNOWN,
                            HMODULE::default(),
                            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                            None,
                            D3D11_SDK_VERSION,
                            Some(&mut device),
                            None,
                            Some(&mut context),
                        ),
                    )?;
                    let device = device.ok_or(fail("missing_d3d_device"))?;
                    let context = context.ok_or(fail("missing_d3d_context"))?;
                    let output1: IDXGIOutput1 = at("output1_failed", output.cast())?;
                    let duplication = at(
                        "desktop_duplication_unavailable",
                        output1.DuplicateOutput(&device),
                    )?;
                    let mode = duplication.GetDesc();
                    if mode.Rotation != DXGI_MODE_ROTATION_IDENTITY
                        || mode.ModeDesc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
                        || mode.ModeDesc.Width != bounds.w as u32
                        || mode.ModeDesc.Height != bounds.h as u32
                    {
                        return Err(fail("duplication_mode_mismatch"));
                    }
                    // Only this crop-sized resource is CPU-readable. The acquired full
                    // desktop resource stays GPU-only and is never mapped or persisted.
                    let descriptor = D3D11_TEXTURE2D_DESC {
                        Width: crop.w as u32,
                        Height: crop.h as u32,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_STAGING,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        ..Default::default()
                    };
                    let mut staging = None;
                    at(
                        "crop_staging_failed",
                        device.CreateTexture2D(&descriptor, None, Some(&mut staging)),
                    )?;
                    let staging = staging.ok_or(fail("missing_crop_staging"))?;
                    let crop_box = D3D11_BOX {
                        left: (crop.x - bounds.x) as u32,
                        top: (crop.y - bounds.y) as u32,
                        front: 0,
                        right: (crop.x - bounds.x + crop.w) as u32,
                        bottom: (crop.y - bounds.y + crop.h) as u32,
                        back: 1,
                    };
                    return Ok(Self {
                        output,
                        bounds,
                        duplication,
                        context,
                        staging,
                        crop_box,
                    });
                }
            }
        }
        Err(fail("crop_must_fit_one_attached_output"))
    }

    fn check_output(&self) -> Result<()> {
        let description = unsafe { at("output_description_failed", self.output.GetDesc())? };
        if !description.AttachedToDesktop.as_bool()
            || description.Rotation != DXGI_MODE_ROTATION_IDENTITY
            || rect(description.DesktopCoordinates)? != self.bounds
        {
            return Err(fail("output_geometry_changed"));
        }
        Ok(())
    }

    fn copy_crop(&self, scope: &Scope, desktop: &IDXGIResource, buffer: &mut Buffer) -> Result<()> {
        scope.check()?;
        self.check_output()?;
        let offset = buffer.pixels.len();
        let stride = scope.crop.w as usize * 4;
        let bytes = stride * scope.crop.h as usize;
        if offset
            .checked_add(bytes)
            .is_none_or(|n| n > buffer.max_pixels)
        {
            return Err(fail("pixel_budget_exhausted"));
        }
        unsafe {
            let source: ID3D11Texture2D = at("desktop_texture_failed", desktop.cast())?;
            let mut description = D3D11_TEXTURE2D_DESC::default();
            source.GetDesc(&mut description);
            if description.Width != self.bounds.w as u32
                || description.Height != self.bounds.h as u32
                || description.Format != DXGI_FORMAT_B8G8R8A8_UNORM
            {
                return Err(fail("desktop_texture_mode_changed"));
            }
            self.context.CopySubresourceRegion(
                &self.staging,
                0,
                0,
                0,
                0,
                &source,
                0,
                Some(&self.crop_box),
            );
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            at(
                "crop_map_failed",
                self.context
                    .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)),
            )?;
            // Always unmap, even if a scope check fails. No CPU copy takes place
            // until the post-Map scope check has succeeded.
            let copied = (|| {
                scope.check()?;
                self.check_output()?;
                let length = (scope.crop.h as usize - 1)
                    .checked_mul(mapped.RowPitch as usize)
                    .and_then(|n| n.checked_add(stride))
                    .ok_or(fail("mapped_size_overflow"))?;
                if mapped.pData.is_null()
                    || mapped.RowPitch < stride as u32
                    || length > isize::MAX as usize
                {
                    return Err(fail("invalid_mapped_crop"));
                }
                let rows = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), length);
                append_rows(
                    &mut buffer.pixels,
                    rows,
                    mapped.RowPitch as usize,
                    stride,
                    scope.crop.h as usize,
                    buffer.max_pixels,
                )
                .map_err(|_| fail("invalid_mapped_rows"))?;
                scope.check()?;
                Ok(())
            })();
            self.context.Unmap(&self.staging, 0);
            if copied.is_err() {
                buffer.pixels.truncate(offset);
            }
            copied
        }
    }
}

/// Frame lifetime guard: even an error path releases the duplication lease.
struct Acquired<'a>(&'a IDXGIOutputDuplication, bool);
impl Acquired<'_> {
    fn release(mut self) -> Result<()> {
        self.1 = false;
        unsafe { at("release_frame_failed", self.0.ReleaseFrame()) }
    }
}
impl Drop for Acquired<'_> {
    fn drop(&mut self) {
        if self.1 {
            unsafe {
                let _ = self.0.ReleaseFrame();
            }
        }
    }
}

struct Timing {
    frequency: i64,
    start: i64,
    end: i64,
    ready: Option<i64>,
}

fn manifest(
    config: &Config,
    buffer: &Buffer,
    stop: Failure,
    timing: Timing,
) -> std::io::Result<()> {
    // No dynamic application strings, paths, titles or text enter this JSON.
    // Complete coverage is deliberately never asserted for a time-bounded run.
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(config.output.join("manifest.json"))?;
    let mut out = BufWriter::new(file);
    writeln!(
        out,
        "{{\"schema\":1,\"format\":\"BGRA8\",\"pixel_file\":\"frames.bgra\",\"width\":{},\"height\":{},\"stride\":{},\"frame_bytes\":{},",
        config.rect.w,
        config.rect.h,
        config.rect.w * 4,
        config.rect.w as usize * config.rect.h as usize * 4
    )?;
    writeln!(
        out,
        "\"pid\":{},\"hwnd\":{},\"rect\":[{},{},{},{}],\"synthetic_fixture_attested\":true,\"privacy_proven_by_hwnd\":false,\"hardware_pointer_composited\":false,",
        config.pid, config.window, config.rect.x, config.rect.y, config.rect.w, config.rect.h
    )?;
    writeln!(
        out,
        "\"qpc_frequency\":{},\"start_qpc\":{},\"end_qpc\":{},\"requested_duration_ms\":{},\"ram_budget_bytes\":{},\"pixel_bytes\":{},",
        timing.frequency,
        timing.start,
        timing.end,
        config.duration_ms,
        config.budget_bytes,
        buffer.pixels.len()
    )?;
    let ready = timing
        .ready
        .map_or_else(|| "null".into(), |ready| ready.to_string());
    let persisted = buffer
        .trace
        .iter()
        .filter(|frame| frame.pixel_offset.is_some())
        .count();
    writeln!(
        out,
        "\"ready_qpc\":{ready},\"persisted_desktop_frames\":{persisted},"
    )?;
    writeln!(
        out,
        "\"stop_reason\":\"{}\",\"hresult\":{},\"complete_coverage\":false,\"requested_duration_reached\":{},\"dropped_desktop_updates\":{},\"desktop_acquisitions\":{},\"cursor_only_acquisitions\":{},\"frames\":[",
        stop.reason,
        stop.hresult,
        stop.reason == "duration_limit",
        buffer.dropped_updates,
        buffer.desktop_updates,
        buffer.cursor_only
    )?;
    for (index, frame) in buffer.trace.iter().enumerate() {
        if index != 0 {
            writeln!(out, ",")?;
        }
        let offset = frame
            .pixel_offset
            .map_or_else(|| "null".into(), |offset| offset.to_string());
        write!(
            out,
            "{{\"acquire_start_qpc\":{},\"acquire_end_qpc\":{},\"copy_end_qpc\":{},\"last_present_qpc\":{},\"last_mouse_qpc\":{},\"accumulated_frames\":{},\"protected_content_masked\":{},\"rects_coalesced\":{},\"cursor_only\":{},\"pixel_offset\":{}}}",
            frame.acquire_start_qpc,
            frame.acquire_end_qpc,
            frame.copy_end_qpc,
            frame.present_qpc,
            frame.mouse_qpc,
            frame.accumulated,
            frame.protected,
            frame.coalesced,
            frame.present_qpc == 0,
            offset
        )?;
    }
    writeln!(out, "]}}")?;
    out.flush()?;
    out.get_ref().sync_all()
}

fn record(config: &Config) -> Result<i32> {
    // This executable uses one thread. Restore its previous DPI context on exit.
    let previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if previous.0.is_null() {
        return Err(fail("physical_dpi_context_failed"));
    }
    let _dpi = Dpi(previous);
    let scope = Scope::pin(config)?;
    let duplication = Duplication::new(config.rect)?;
    let mut frequency = 0;
    unsafe {
        at(
            "qpc_frequency_failed",
            QueryPerformanceFrequency(&mut frequency),
        )?;
    }
    if frequency <= 0 {
        return Err(fail("invalid_qpc_frequency"));
    }
    let mut buffer =
        Buffer::new(config.budget_bytes, 16384).map_err(|_| fail("ram_allocation_failed"))?;
    // Drive-qualified destination, no UNC path or overwrite of an old run.
    if !matches!(config.output.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    {
        return Err(fail("output_must_be_local_drive"));
    }
    fs::create_dir(&config.output).map_err(|_| fail("new_output_directory_required"))?;
    scope.check()?;
    let start = qpc()?;
    let started = Instant::now();
    let deadline = started + Duration::from_millis(config.duration_ms);
    // READY follows a successfully cropped baseline, so the driver can start
    // synthetic keys only after the acquisition path is demonstrably running.
    let mut ready = None;
    let mut stop = fail("duration_limit");
    let mut last_qpc = start;
    while Instant::now() < deadline {
        if let Err(error) = scope.check().and_then(|_| duplication.check_output()) {
            stop = error;
            break;
        }
        if buffer.trace.len() == buffer.max_trace {
            stop = fail("trace_budget_exhausted");
            break;
        }
        let acquire_start = match qpc() {
            Ok(value) => value,
            Err(error) => {
                stop = error;
                break;
            }
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut desktop = None;
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .clamp(1, 10) as u32;
        let acquired = unsafe {
            duplication
                .duplication
                .AcquireNextFrame(remaining, &mut info, &mut desktop)
        };
        match acquired {
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
            Err(error) => {
                stop = Failure {
                    reason: if error.code() == DXGI_ERROR_ACCESS_LOST {
                        "access_lost"
                    } else {
                        "acquire_failed"
                    },
                    hresult: error.code().0,
                };
                break;
            }
            Ok(()) => (),
        }
        let lease = Acquired(&duplication.duplication, true);
        let acquire_end = match qpc() {
            Ok(value) => value,
            Err(error) => {
                stop = error;
                break;
            }
        };
        last_qpc = acquire_end;
        let meta = Meta {
            acquire_start_qpc: acquire_start,
            acquire_end_qpc: acquire_end,
            present_qpc: info.LastPresentTime,
            mouse_qpc: info.LastMouseUpdateTime,
            accumulated: info.AccumulatedFrames,
            protected: info.ProtectedContentMaskedOut.as_bool(),
            coalesced: info.RectsCoalesced.as_bool(),
            ..Meta::default()
        };
        if buffer.observe(meta).is_err() {
            stop = fail("invalid_frame_metadata");
            break;
        }
        let captured = (|| {
            scope.check()?;
            if meta.protected {
                return Err(fail("protected_content_masked"));
            }
            if meta.present_qpc != 0 {
                let offset = buffer.pixels.len();
                let desktop = desktop.as_ref().ok_or(fail("missing_desktop_resource"))?;
                duplication.copy_crop(&scope, desktop, &mut buffer)?;
                buffer.trace.last_mut().unwrap().pixel_offset = Some(offset);
            }
            let done = qpc()?;
            last_qpc = done;
            buffer.trace.last_mut().unwrap().copy_end_qpc = done;
            Ok(())
        })();
        let released = lease.release();
        if let Err(error) = captured.and(released) {
            stop = error;
            break;
        }
        if ready.is_none() && !buffer.pixels.is_empty() {
            ready = Some(last_qpc);
            println!("READY: start_qpc={start} baseline_qpc={last_qpc} frequency={frequency}");
            let _ = std::io::stdout().flush();
        }
    }
    let end = match qpc() {
        Ok(end) => end,
        Err(error) => {
            stop = error;
            last_qpc
        }
    };
    // All file I/O happens after the acquisition loop; no per-frame PNG encoder.
    let mut pixels = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(config.output.join("frames.bgra"))
        .map_err(|_| fail("pixel_file_create_failed"))?;
    pixels
        .write_all(&buffer.pixels)
        .and_then(|_| pixels.sync_all())
        .map_err(|_| fail("pixel_file_write_failed"))?;
    manifest(
        config,
        &buffer,
        stop,
        Timing {
            frequency,
            start,
            end,
            ready,
        },
    )
    .map_err(|_| fail("manifest_write_failed"))?;
    println!(
        "SUMMARY: stop={} desktop={} cursor_only={} dropped={} bytes={} complete_coverage=false",
        stop.reason,
        buffer.desktop_updates,
        buffer.cursor_only,
        buffer.dropped_updates,
        buffer.pixels.len()
    );
    // 0 = requested bounded run persisted without reported loss; never a promise
    // of every application/compositor update. 3 = partial/empty/dropped recording.
    Ok(
        if stop.reason == "duration_limit"
            && buffer.dropped_updates == 0
            && !buffer.pixels.is_empty()
        {
            0
        } else {
            3
        },
    )
}

pub fn run(config: Config) -> std::result::Result<i32, String> {
    record(&config)
        .map_err(|error| format!("{}; HRESULT=0x{:08X}", error.reason, error.hresult as u32))
}
