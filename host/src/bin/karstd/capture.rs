//! The built-in screen capture and H.264 encoder.
//!
//! Windows hands over each new picture of the screen as a texture on the graphics card
//! (desktop duplication). The card scales it and turns it into the encoder's colour format,
//! and its own H.264 encoder (through Media Foundation) compresses it. Nothing is copied to
//! main memory but the compressed result, and the bitrate, the size and key frames can be
//! changed while it runs, which is what following the connection's speed needs.
//!
//! It all runs on one thread of its own. That thread moves along when Windows changes desktop,
//! to the sign-in screen and back, so the picture goes on without a new encoder.

use anyhow::{anyhow, bail, Result};
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use windows::core::{Interface, GUID, VARIANT};
use windows::Win32::Foundation::{HANDLE, HMODULE, HWND, TRUE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

/// What the rest of karstd asks of the capture while it runs.
pub struct Control {
    /// Bits per second the encoder should produce.
    pub bitrate: AtomicU32,
    /// The picture is made no higher than this many lines; 0 is the screen's own size.
    pub max_height: AtomicU32,
    /// Pictures per second while the screen is changing.
    pub fps: AtomicU32,
    /// Set to ask for a key frame: a picture that needs none before it.
    pub key: AtomicBool,
    pub stop: AtomicBool,
}

impl Control {
    pub fn new(bitrate: u32) -> Arc<Control> {
        Arc::new(Control {
            bitrate: AtomicU32::new(bitrate),
            max_height: AtomicU32::new(0),
            fps: AtomicU32::new(30),
            key: AtomicBool::new(true),
            stop: AtomicBool::new(false),
        })
    }
}

pub enum Event {
    /// The encoder is running: its name, and the size of the picture it makes.
    Started { encoder: String, width: u32, height: u32 },
    /// One compressed picture. `time` counts in 1/90000 s from the start of the capture.
    /// `made` is when it came out of the encoder, `took` the milliseconds from the screen to there.
    Frame { data: Vec<u8>, key: bool, time: u32, made: std::time::Instant, took: u32 },
    /// The capture has ended; the text says why if it was not asked to.
    Stopped(String),
}

pub fn start(control: Arc<Control>, out: UnboundedSender<Event>) {
    std::thread::Builder::new()
        .name("capture".into())
        .spawn(move || {
            let result = unsafe { run(&control, &out) };
            let _ = out.send(Event::Stopped(result.err().map(|e| e.to_string()).unwrap_or_default()));
        })
        .ok();
}

// ── The screen ────────────────────────────────────────────────────────────────

struct Screen {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    width: u32,
    height: u32,
    /// The name Windows knows this screen under, and where it is on the desktop.
    name: String,
    left: i32,
    top: i32,
    /// Our own copy of the latest picture; Windows wants its texture back at once.
    last: Option<ID3D11Texture2D>,
    /// A few rows of the picture, copied where the processor can read them: enough to tell
    /// a black picture from a real one.
    probe: Option<ID3D11Texture2D>,
    /// Set while the monitor is off. Windows then hands out a black picture this way, so the
    /// screen is read the way a screenshot is.
    plain: Option<Plain>,
    checked: Instant,
}

/// Reads the screen through GDI, which still has the picture when the monitor is off.
struct Plain {
    memory: HDC,
    bitmap: HBITMAP,
    bits: *mut u8,
    before: Vec<u8>,
    shot: Instant,
}

impl Plain {
    unsafe fn new(width: u32, height: u32) -> Result<Plain> {
        let screen = GetDC(HWND::default());
        let memory = CreateCompatibleDC(screen);
        ReleaseDC(HWND::default(), screen);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(memory, &info, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0)?;
        SelectObject(memory, HGDIOBJ(bitmap.0));
        Ok(Plain { memory, bitmap, bits: bits as *mut u8, before: Vec::new(), shot: Instant::now() - Duration::from_secs(1) })
    }

    /// Takes a picture of the part of the desktop at left, top; false when Windows refused.
    unsafe fn shoot(&mut self, left: i32, top: i32, width: u32, height: u32) -> bool {
        let screen = GetDC(HWND::default());
        let ok = BitBlt(self.memory, 0, 0, width as i32, height as i32, screen, left, top, SRCCOPY).is_ok();
        ReleaseDC(HWND::default(), screen);
        self.shot = Instant::now();
        ok
    }

    fn pixels(&self, width: u32, height: u32) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits, (width * height * 4) as usize) }
    }
}

impl Drop for Plain {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.memory);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
        }
    }
}

/// True when nothing in these pixels has any colour.
fn all_black(pixels: &[u8]) -> bool {
    pixels.chunks_exact(4).all(|p| p[0] == 0 && p[1] == 0 && p[2] == 0)
}

enum Grab {
    New,
    Same,
    Lost,
}

impl Screen {
    unsafe fn open() -> Result<Screen> {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        // The main screen is the one whose top left corner is the origin of the desktop.
        let wanted = crate::screens::chosen().map(|s| s.device);
        let mut pick: Option<(IDXGIAdapter1, IDXGIOutput, bool)> = None;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            a += 1;
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                let Ok(desc) = output.GetDesc() else { continue };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let name = String::from_utf16_lossy(&desc.DeviceName[..desc.DeviceName.iter().position(|&c| c == 0).unwrap_or(desc.DeviceName.len())]);
                let main = match &wanted {
                    Some(wanted) => *wanted == name,
                    None => desc.DesktopCoordinates.left == 0 && desc.DesktopCoordinates.top == 0,
                };
                if main || pick.is_none() {
                    pick = Some((adapter.clone(), output, main));
                }
            }
            if matches!(pick, Some((_, _, true))) {
                break;
            }
        }
        let (adapter, output, _) = pick.ok_or_else(|| anyhow!("no screen is attached"))?;
        let desc = output.GetDesc()?;
        let mut device = None;
        let mut context = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let device = device.ok_or_else(|| anyhow!("no graphics device"))?;
        let context = context.ok_or_else(|| anyhow!("no graphics device"))?;
        // The encoder uses the device from threads of its own.
        if let Ok(shared) = context.cast::<ID3D11Multithread>() {
            let _ = shared.SetMultithreadProtected(TRUE);
        }
        let duplication = output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)?;
        Ok(Screen {
            device,
            context,
            duplication,
            width: (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left) as u32,
            height: (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top) as u32,
            name: String::from_utf16_lossy(&desc.DeviceName[..desc.DeviceName.iter().position(|&c| c == 0).unwrap_or(desc.DeviceName.len())]),
            left: desc.DesktopCoordinates.left,
            top: desc.DesktopCoordinates.top,
            last: None,
            probe: None,
            plain: None,
            checked: Instant::now() - Duration::from_secs(10),
        })
    }

    /// Whether the picture Windows hands out is black all over, by a few of its rows.
    unsafe fn black(&mut self, picture: &ID3D11Texture2D) -> bool {
        const ROWS: u32 = 16;
        if self.probe.is_none() {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: self.width,
                Height: ROWS,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut probe = None;
            if self.device.CreateTexture2D(&desc, None, Some(&mut probe)).is_err() {
                return false;
            }
            self.probe = probe;
        }
        let Some(probe) = self.probe.as_ref() else { return false };
        for i in 0..ROWS {
            let y = (i * 2 + 1) * self.height / (ROWS * 2);
            let row = D3D11_BOX { left: 0, top: y, front: 0, right: self.width, bottom: y + 1, back: 1 };
            self.context.CopySubresourceRegion(probe, 0, 0, i, 0, picture, 0, Some(&row));
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if self.context.Map(probe, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).is_err() {
            return false;
        }
        let mut black = true;
        for i in 0..ROWS as usize {
            let row = std::slice::from_raw_parts((mapped.pData as *const u8).add(i * mapped.RowPitch as usize), self.width as usize * 4);
            if !all_black(row) {
                black = false;
                break;
            }
        }
        self.context.Unmap(probe, 0);
        black
    }

    /// The monitor is off when Windows hands out a black picture while the screen, read the
    /// other way, is not black. Then that other way takes over.
    unsafe fn turn_plain_if_off(&mut self) -> bool {
        self.checked = Instant::now();
        // No picture at all counts as black: with the monitor off there may never be one.
        let dark = match self.last.clone() {
            Some(last) => self.black(&last),
            None => true,
        };
        if !dark {
            return false;
        }
        let Ok(mut plain) = Plain::new(self.width, self.height) else { return false };
        if !plain.shoot(self.left, self.top, self.width, self.height) || all_black(plain.pixels(self.width, self.height)) {
            return false;
        }
        karst::log!("video: the monitor is off, so the screen is read the slow way");
        // The picture just taken was only a test; the next call takes the first one to send.
        plain.shot = Instant::now() - Duration::from_secs(1);
        self.plain = Some(plain);
        true
    }

    /// The texture the pictures are kept in, whichever way they are read.
    unsafe fn make_last(&mut self, width: u32, height: u32) -> Result<()> {
        self.width = width;
        self.height = height;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        self.device.CreateTexture2D(&desc, None, Some(&mut texture))?;
        self.last = texture;
        Ok(())
    }

    /// The slow way: a screenshot through GDI, sent on when it differs from the last one.
    unsafe fn grab_plain(&mut self, wait: u32) -> Grab {
        // Now and then: is the monitor on again? Then Windows hands out real pictures again.
        if self.checked.elapsed() > Duration::from_secs(3) {
            self.checked = Instant::now();
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            match self.duplication.AcquireNextFrame(0, &mut info, &mut resource) {
                Ok(()) => {
                    let picture: Option<ID3D11Texture2D> = resource.as_ref().and_then(|r| r.cast().ok());
                    let live = match &picture {
                        Some(picture) => !self.black(picture),
                        None => false,
                    };
                    if live {
                        if let (Some(picture), Some(last)) = (&picture, &self.last) {
                            self.context.CopyResource(last, picture);
                        }
                    }
                    drop(resource);
                    let _ = self.duplication.ReleaseFrame();
                    if live {
                        self.plain = None;
                        karst::log!("video: the monitor is on again");
                        return Grab::New;
                    }
                }
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {}
                Err(_) => return Grab::Lost,
            }
        }
        let (left, top, width, height) = (self.left, self.top, self.width, self.height);
        let Some(plain) = self.plain.as_mut() else { return Grab::Same };
        if plain.shot.elapsed() < Duration::from_millis(30) {
            std::thread::sleep(Duration::from_millis(wait as u64));
            return Grab::Same;
        }
        if !plain.shoot(left, top, width, height) {
            std::thread::sleep(Duration::from_millis(wait as u64));
            return Grab::Same;
        }
        // GDI leaves the fourth byte of each pixel at zero; the picture is not see-through.
        let pixels = std::slice::from_raw_parts_mut(plain.bits, (width * height * 4) as usize);
        for px in pixels.chunks_exact_mut(4) {
            px[3] = 255;
        }
        if pixels == plain.before.as_slice() {
            std::thread::sleep(Duration::from_millis(wait as u64));
            return Grab::Same;
        }
        plain.before.clear();
        plain.before.extend_from_slice(pixels);
        let sent = plain.bits as *const std::ffi::c_void;
        if self.last.is_none() && self.make_last(width, height).is_err() {
            return Grab::Lost;
        }
        if let Some(last) = self.last.as_ref() {
            self.context.UpdateSubresource(last, 0, None, sent, width * 4, 0);
        }
        Grab::New
    }

    /// Waits up to `wait` for a new picture of the screen.
    unsafe fn grab(&mut self, wait: u32) -> Grab {
        if self.plain.is_some() {
            return self.grab_plain(wait);
        }
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        match self.duplication.AcquireNextFrame(wait, &mut info, &mut resource) {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                if self.checked.elapsed() > Duration::from_secs(2) && self.turn_plain_if_off() {
                    return self.grab_plain(0);
                }
                return Grab::Same;
            }
            Err(_) => return Grab::Lost,
        }
        // A report about the pointer alone carries no new picture.
        let mut result = if info.LastPresentTime != 0 || self.last.is_none() { Grab::New } else { Grab::Same };
        if matches!(result, Grab::New) {
            let copied = (|| -> Result<()> {
                let frame: ID3D11Texture2D = resource.as_ref().ok_or_else(|| anyhow!("no picture"))?.cast()?;
                if self.last.is_none() {
                    let mut desc = D3D11_TEXTURE2D_DESC::default();
                    frame.GetDesc(&mut desc);
                    self.make_last(desc.Width, desc.Height)?;
                }
                self.context.CopyResource(self.last.as_ref().unwrap(), &frame);
                Ok(())
            })();
            if copied.is_err() {
                result = Grab::Lost;
            }
        }
        drop(resource);
        let _ = self.duplication.ReleaseFrame();
        if matches!(result, Grab::New) && self.checked.elapsed() > Duration::from_secs(2) && self.turn_plain_if_off() {
            return self.grab_plain(0);
        }
        result
    }
}

// ── Scaling and colour conversion on the graphics card ───────────────────────

struct Converter {
    context: ID3D11VideoContext,
    processor: ID3D11VideoProcessor,
    input: ID3D11VideoProcessorInputView,
    /// The encoder may still be reading a picture while the next one is made, so they take turns.
    outputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
    /// The part of the screen that is sent: left, top, width, height.
    area: (u32, u32, u32, u32),
}

impl Converter {
    unsafe fn new(screen: &Screen, width: u32, height: u32) -> Result<Converter> {
        let source = screen.last.as_ref().ok_or_else(|| anyhow!("no picture yet"))?;
        let device: ID3D11VideoDevice = screen.device.cast()?;
        let context: ID3D11VideoContext = screen.context.cast()?;
        let rate = DXGI_RATIONAL { Numerator: 30, Denominator: 1 };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: screen.width,
            InputHeight: screen.height,
            OutputFrameRate: rate,
            OutputWidth: width,
            OutputHeight: height,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let enumerator = device.CreateVideoProcessorEnumerator(&content)?;
        let processor = device.CreateVideoProcessor(&enumerator, 0)?;
        let view = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
        };
        let mut input = None;
        device.CreateVideoProcessorInputView(source, &enumerator, &view, Some(&mut input))?;
        let input = input.ok_or_else(|| anyhow!("no input view"))?;
        let mut outputs = Vec::new();
        for _ in 0..6 {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            screen.device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            let texture = texture.ok_or_else(|| anyhow!("no texture"))?;
            let view = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let mut output = None;
            device.CreateVideoProcessorOutputView(&texture, &enumerator, &view, Some(&mut output))?;
            outputs.push((texture, output.ok_or_else(|| anyhow!("no output view"))?));
        }
        // The screen is full-range RGB; the video is BT.709 in the usual 16-235 range.
        context.VideoProcessorSetStreamColorSpace(&processor, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 });
        context.VideoProcessorSetOutputColorSpace(&processor, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) });
        context.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        Ok(Converter { context, processor, input, outputs, next: 0, area: (0, 0, screen.width, screen.height) })
    }

    unsafe fn convert(&mut self) -> Result<ID3D11Texture2D> {
        let (texture, view) = &self.outputs[self.next];
        self.next = (self.next + 1) % self.outputs.len();
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: TRUE,
            pInputSurface: ManuallyDrop::new(Some(self.input.clone())),
            ..Default::default()
        };
        let (x, y, w, h) = self.area;
        let part = windows::Win32::Foundation::RECT { left: x as i32, top: y as i32, right: (x + w) as i32, bottom: (y + h) as i32 };
        self.context.VideoProcessorSetStreamSourceRect(&self.processor, 0, TRUE, Some(&part));
        let result = self.context.VideoProcessorBlt(&self.processor, view, 0, std::slice::from_ref(&stream));
        ManuallyDrop::drop(&mut stream.pInputSurface);
        result?;
        Ok(texture.clone())
    }
}

// ── The encoder ───────────────────────────────────────────────────────────────

struct Encoder {
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    codec: Option<ICodecAPI>,
    name: String,
    input_id: u32,
    output_id: u32,
    /// How many pictures the encoder has asked for and not been given yet.
    wanted: u32,
    bitrate: u32,
    /// SPS and PPS, for encoders that do not repeat them in front of every key frame.
    header: Vec<u8>,
    provides_samples: bool,
    output_size: u32,
    can_force_key: bool,
    _manager: IMFDXGIDeviceManager,
}

unsafe fn set(codec: &ICodecAPI, key: &GUID, value: VARIANT) -> bool {
    codec.SetValue(key, &value).is_ok()
}

unsafe fn video_type(subtype: &GUID, width: u32, height: u32) -> Result<IMFMediaType> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64)?;
    t.SetUINT64(&MF_MT_FRAME_RATE, (30u64 << 32) | 1)?;
    t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    // Written into the stream, so that the phone shows the colours as they were converted.
    let _ = t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
    let _ = t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
    let _ = t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
    let _ = t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
    Ok(t)
}

impl Encoder {
    /// Tries the graphics cards' own encoders in the order Windows prefers them.
    unsafe fn new(device: &ID3D11Device, width: u32, height: u32, bitrate: u32) -> Result<Encoder> {
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )?;
        let activates: Vec<IMFActivate> = (0..count as usize).filter_map(|i| (*list.add(i)).take()).collect();
        CoTaskMemFree(Some(list as *const _));
        let mut why = String::from("this computer's graphics card has no H.264 encoder");
        for activate in activates {
            let mut name = String::from("graphics card");
            let mut text = windows::core::PWSTR::null();
            let mut length = 0u32;
            if activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut text, &mut length).is_ok() {
                name = text.to_string().unwrap_or(name);
                CoTaskMemFree(Some(text.0 as *const _));
            }
            match Self::with(&activate, device, width, height, bitrate, &name) {
                Ok(encoder) => return Ok(encoder),
                Err(e) => {
                    why = format!("{name}: {e}");
                    let _ = activate.ShutdownObject();
                }
            }
        }
        bail!("{why}")
    }

    unsafe fn with(activate: &IMFActivate, device: &ID3D11Device, width: u32, height: u32, bitrate: u32, name: &str) -> Result<Encoder> {
        let transform: IMFTransform = activate.ActivateObject()?;
        let attributes = transform.GetAttributes()?;
        attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);

        let mut token = 0u32;
        let mut manager = None;
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.ok_or_else(|| anyhow!("no device manager"))?;
        manager.ResetDevice(device, token)?;
        transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;

        let mut input_id = [0u32];
        let mut output_id = [0u32];
        if transform.GetStreamIDs(&mut input_id, &mut output_id).is_err() {
            (input_id, output_id) = ([0], [0]);
        }
        let (input_id, output_id) = (input_id[0], output_id[0]);

        let codec = transform.cast::<ICodecAPI>().ok();
        let tune = |codec: &ICodecAPI| {
            // Made for a live picture: steady, with no pictures held back to look ahead.
            if !set(codec, &CODECAPI_AVEncCommonRateControlMode, VARIANT::from(eAVEncCommonRateControlMode_LowDelayVBR.0 as u32)) {
                set(codec, &CODECAPI_AVEncCommonRateControlMode, VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32));
            }
            set(codec, &CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(bitrate));
            set(codec, &CODECAPI_AVEncCommonMaxBitRate, VARIANT::from(bitrate + bitrate / 2));
            // No single picture may take more than about a third of a second to send. After a
            // click the first picture is then coarse but there at once, and it sharpens after.
            let short = set(codec, &CODECAPI_AVEncCommonBufferSize, VARIANT::from(bitrate / 8 / 3));
            if std::env::var("KARST_TRACE").is_ok() {
                eprintln!("encoder: picture size limit {short}");
            }
            set(codec, &CODECAPI_AVLowLatencyMode, VARIANT::from(true));
            set(codec, &CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));
            // Key frames are large. They are made when the phone asks for one, not by the clock.
            set(codec, &CODECAPI_AVEncMPVGOPSize, VARIANT::from(3600u32));
            // A screen, not a camera: mostly still, with sharp edges. Encoders that know the
            // difference spend their bits on getting still parts sharp.
            let screen = set(codec, &CODECAPI_AVScenarioInfo, VARIANT::from(eAVScenarioInfo_DisplayRemoting.0 as u32));
            let care = set(codec, &CODECAPI_AVEncCommonQualityVsSpeed, VARIANT::from(100u32));
            if std::env::var("KARST_TRACE").is_ok() {
                eprintln!("encoder {name}: screen content {screen}, quality over speed {care}");
            }
        };
        if let Some(codec) = &codec {
            tune(codec);
        }
        let out_type = video_type(&MFVideoFormat_H264, width, height)?;
        out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        transform.SetOutputType(output_id, &out_type, 0)?;
        transform.SetInputType(input_id, &video_type(&MFVideoFormat_NV12, width, height)?, 0)?;
        if let Some(codec) = &codec {
            tune(codec);
        }

        let mut header = Vec::new();
        if let Ok(current) = transform.GetOutputCurrentType(output_id) {
            if let Ok(size) = current.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                let mut blob = vec![0u8; size as usize];
                if current.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None).is_ok() {
                    header = blob;
                }
            }
        }
        let info = transform.GetOutputStreamInfo(output_id)?;
        let provides_samples =
            info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
        let events: IMFMediaEventGenerator = transform.cast()?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(Encoder {
            transform,
            events,
            codec,
            name: name.to_string(),
            input_id,
            output_id,
            wanted: 0,
            bitrate,
            header,
            provides_samples,
            output_size: info.cbSize.max(width * height),
            can_force_key: true,
            _manager: manager,
        })
    }

    unsafe fn set_bitrate(&mut self, bitrate: u32) {
        if let Some(codec) = &self.codec {
            set(codec, &CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(bitrate));
            set(codec, &CODECAPI_AVEncCommonMaxBitRate, VARIANT::from(bitrate + bitrate / 2));
            // No single picture may take more than about a third of a second to send. After a
            // click the first picture is then coarse but there at once, and it sharpens after.
            let short = set(codec, &CODECAPI_AVEncCommonBufferSize, VARIANT::from(bitrate / 8 / 3));
            if std::env::var("KARST_TRACE").is_ok() {
                eprintln!("encoder: picture size limit {short}");
            }
        }
        self.bitrate = bitrate;
    }

    /// Asks for the next picture to be a key frame. False if this encoder cannot be asked.
    unsafe fn force_key(&mut self) -> bool {
        if self.can_force_key {
            self.can_force_key = self.codec.as_ref().is_some_and(|c| set(c, &CODECAPI_AVEncVideoForceKeyFrame, VARIANT::from(1u32)));
        }
        self.can_force_key
    }

    unsafe fn feed(&mut self, texture: &ID3D11Texture2D, time: i64) -> Result<()> {
        let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(time)?;
        sample.SetSampleDuration(333_333)?;
        self.transform.ProcessInput(self.input_id, &sample, 0)?;
        self.wanted = self.wanted.saturating_sub(1);
        Ok(())
    }

    /// Takes what the encoder has to say: that it wants a picture, or that one is ready.
    unsafe fn pump(&mut self, mut ready: impl FnMut(Vec<u8>, bool, i64)) -> Result<()> {
        loop {
            let event = match self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                Ok(event) => event,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                Err(e) => return Err(e.into()),
            };
            let kind = event.GetType()?;
            if kind == METransformNeedInput.0 as u32 {
                self.wanted += 1;
            } else if kind == METransformHaveOutput.0 as u32 {
                if let Some((data, key, time)) = self.take()? {
                    ready(data, key, time);
                }
            }
        }
    }

    unsafe fn take(&mut self) -> Result<Option<(Vec<u8>, bool, i64)>> {
        let mut ours = None;
        if !self.provides_samples {
            let sample = MFCreateSample()?;
            sample.AddBuffer(&MFCreateMemoryBuffer(self.output_size)?)?;
            ours = Some(sample);
        }
        let mut output = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: self.output_id,
            pSample: ManuallyDrop::new(ours),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        let result = self.transform.ProcessOutput(0, &mut output, &mut status);
        let sample = ManuallyDrop::take(&mut output[0].pSample);
        ManuallyDrop::drop(&mut output[0].pEvents);
        match result {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                // The encoder settled on the details of its output; it wants that confirmed.
                let wanted = self.transform.GetOutputAvailableType(self.output_id, 0)?;
                self.transform.SetOutputType(self.output_id, &wanted, 0)?;
                return Ok(None);
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        let Some(sample) = sample else { return Ok(None) };
        let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
        let time = sample.GetSampleTime().unwrap_or(0);
        let buffer = sample.ConvertToContiguousBuffer()?;
        let mut bytes = std::ptr::null_mut();
        let mut length = 0u32;
        buffer.Lock(&mut bytes, None, Some(&mut length))?;
        let mut data = Vec::with_capacity(length as usize + self.header.len());
        let body = std::slice::from_raw_parts(bytes, length as usize);
        if key && !self.header.is_empty() && !has_parameter_sets(body) {
            data.extend_from_slice(&self.header);
        }
        data.extend_from_slice(body);
        let _ = buffer.Unlock();
        Ok(Some((data, key, time)))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
            // The NVIDIA encoder still has work under way on a thread of Windows' own after
            // it was shut down, and crashed there (0xc0000005 in RtlEnterCriticalSection) when
            // it was let go of at once. So it is kept for a few seconds more.
            let kept = Kept((self.transform.clone(), self.events.clone(), self.codec.clone(), self._manager.clone()));
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(3));
                drop(kept);
            });
        }
    }
}

/// An encoder's parts on their way to being let go of. Media Foundation's objects may be
/// used from any thread.
struct Kept(#[allow(dead_code)] (IMFTransform, IMFMediaEventGenerator, Option<ICodecAPI>, IMFDXGIDeviceManager));
unsafe impl Send for Kept {}

/// Whether the picture starts with its own SPS (NAL type 7), as a key frame must for a phone
/// that joins or has lost the earlier ones.
fn has_parameter_sets(data: &[u8]) -> bool {
    let head = &data[..data.len().min(64)];
    head.windows(4).any(|w| w[0] == 0 && w[1] == 0 && w[2] == 1 && w[3] & 0x1f == 7)
}

// ── The loop ──────────────────────────────────────────────────────────────────

/// The size of the picture for a screen of `width` x `height` held to `max_height` lines.
fn fit(width: u32, height: u32, max_height: u32) -> (u32, u32) {
    let (mut w, mut h) = (width, height);
    if max_height != 0 && max_height < height {
        h = max_height;
        w = (width as u64 * max_height as u64 / height as u64) as u32;
    }
    // Encoders want even sizes.
    ((w.max(64) + 1) & !1, (h.max(64) + 1) & !1)
}

/// The part of the screen to send: all of it, or in window mode the one window.
fn area_of(screen: &Screen) -> (u32, u32, u32, u32) {
    let whole = (0, 0, screen.width, screen.height);
    let Some((x, y, w, h)) = crate::input::view() else { return whole };
    // A window's place is counted across the desktop, the picture's from this screen's corner.
    let (x, y) = (x - screen.left, y - screen.top);
    let (x, y) = ((x.max(0) as u32).min(screen.width.saturating_sub(2)), (y.max(0) as u32).min(screen.height.saturating_sub(2)));
    let (w, h) = ((w.max(2) as u32).min(screen.width - x), (h.max(2) as u32).min(screen.height - y));
    (x, y, w, h)
}

unsafe fn run(control: &Control, out: &UnboundedSender<Event>) -> Result<()> {
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
    let begun = Instant::now();
    let mut running = false;
    let mut failures = 0u32;
    let mut said: Option<(u32, u32)> = None;
    while !control.stop.load(Ordering::Relaxed) {
        // The sign-in screen is a desktop of its own; the capture has to be made from it.
        crate::input::attach();
        let mut screen = match Screen::open() {
            Ok(screen) => screen,
            Err(e) => {
                // While Windows shows a prompt that this program may not see, there is no
                // picture to be had. At the very start that means: use the other way.
                failures += 1;
                if !running && failures > 12 {
                    bail!("the screen cannot be captured: {e}");
                }
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
        };
        if !matches!(screen.grab(500), Grab::New) {
            failures += 1;
            if !running && failures > 12 {
                bail!("the screen gave no picture");
            }
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let mut area = area_of(&screen);
        let mut size = fit(area.2, area.3, control.max_height.load(Ordering::Relaxed));
        let mut converter = Converter::new(&screen, size.0, size.1)?;
        converter.area = area;
        let mut encoder = Encoder::new(&screen.device, size.0, size.1, control.bitrate.load(Ordering::Relaxed))?;
        control.key.store(true, Ordering::Relaxed);
        let mut fresh = true;
        let mut next = Instant::now();
        let mut last_fed = Instant::now();
        let mut starved = Instant::now();
        // After a change the picture is coarse at first. It is then sent again at full pace,
        // each time sharper, until there is nothing left to improve.
        let mut refine_until = Instant::now();
        let mut small = 0u32;
        // What has been made but, at the pace the connection allows, is still on its way out,
        // in bits. Pictures are let out one after the other, so whatever waits here stands in
        // the way of the next one: the picture of a click that was just made.
        let mut waiting;
        loop {
            if control.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            // Another screen was chosen, or this one went away: the capture starts again there.
            if crate::screens::chosen().is_some_and(|s| s.device != screen.name) {
                break;
            }
            let part = area_of(&screen);
            if part != area {
                // The window was moved: the same picture size, cut from another place.
                area = part;
                converter.area = area;
                fresh = true;
            }
            let wanted = fit(area.2, area.3, control.max_height.load(Ordering::Relaxed));
            if wanted != size {
                // Another size takes another encoder, on the same screen.
                size = wanted;
                drop(encoder);
                converter = Converter::new(&screen, size.0, size.1)?;
                converter.area = area;
                encoder = Encoder::new(&screen.device, size.0, size.1, control.bitrate.load(Ordering::Relaxed))?;
                control.key.store(true, Ordering::Relaxed);
                fresh = true;
            }
            if said != Some(size) {
                said = Some(size);
                let _ = out.send(Event::Started { encoder: encoder.name.clone(), width: size.0, height: size.1 });
            }
            let bitrate = control.bitrate.load(Ordering::Relaxed);
            if bitrate.abs_diff(encoder.bitrate) * 20 > encoder.bitrate {
                encoder.set_bitrate(bitrate);
            }
            // A picture far below its share of the bits has nothing left to improve.
            let little = (bitrate / control.fps.load(Ordering::Relaxed).clamp(1, 60) / 32).clamp(300, 1500) as usize;
            encoder.pump(|data, key, time| {
                running = true;
                failures = 0;
                small = if data.len() < little { small + 1 } else { 0 };
                crate::delay::produced(data.len() as u64 * 8);
                let took = (begun.elapsed().as_nanos() as i64 / 100 - time).max(0) / 10_000;
                let _ = out.send(Event::Frame { data, key, time: (time * 9 / 1000) as u32, made: Instant::now(), took: took as u32 });
            })?;

            let now = Instant::now();
            waiting = crate::delay::in_flight();
            if encoder.wanted == 0 {
                // An encoder that takes nothing for seconds has stopped working.
                if starved.elapsed() > Duration::from_secs(5) {
                    bail!("{} stopped taking pictures", encoder.name);
                }
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            starved = now;
            if now < next {
                std::thread::sleep((next - now).min(Duration::from_millis(4)));
                continue;
            }
            match screen.grab(4) {
                Grab::New => fresh = true,
                Grab::Same => {}
                Grab::Lost => break,
            }
            let key = control.key.load(Ordering::Relaxed);
            // A still screen is sent again now and then: each time it gets sharper, and the
            // phone sees that the connection is alive.
            // Sharpening only uses what is free: it never makes a new picture wait.
            // Right after a large picture the encoder holds back for a moment and makes small ones
            // whatever is left to improve, so only a full second of them counts as done.
            let done = small >= control.fps.load(Ordering::Relaxed).clamp(1, 60);
            let refining = now < refine_until && !done && waiting < bitrate as f64 * 0.1;
            let again = refining || last_fed.elapsed() > Duration::from_millis(500);
            if !(fresh || key || again) {
                continue;
            }
            // With too much on its way already, this picture is left out. The next one shows
            // the screen as it is by then, which is what matters.
            if !key && waiting > bitrate as f64 * 0.3 {
                continue;
            }
            if key {
                if !encoder.force_key() {
                    // This encoder only starts with a key frame; so it is started again.
                    drop(encoder);
                    encoder = Encoder::new(&screen.device, size.0, size.1, bitrate)?;
                    encoder.can_force_key = false;
                    control.key.store(false, Ordering::Relaxed);
                    fresh = true;
                    continue;
                }
                control.key.store(false, Ordering::Relaxed);
            }
            let texture = converter.convert()?;
            encoder.feed(&texture, begun.elapsed().as_nanos() as i64 / 100)?;
            if fresh || key {
                refine_until = now + Duration::from_secs(10);
                small = 0;
            }
            fresh = false;
            last_fed = Instant::now();
            let fps = control.fps.load(Ordering::Relaxed).clamp(1, 60);
            next = now + Duration::from_micros(1_000_000 / fps as u64);
        }
        // The screen was taken away: another desktop, another resolution. Start again on it.
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}
