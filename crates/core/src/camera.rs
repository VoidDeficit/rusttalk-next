//! Camera selection and capture for native video tracks (V4L2 on Linux, Media Foundation on
//! Windows, AVFoundation on macOS). Frames are converted to I420 on a capture thread and fed
//! to a LiveKit source.

use std::{
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crate::screen::rgba_to_i420;
use anyhow::{Context, Result, anyhow, ensure};
use livekit::webrtc::{
    video_frame::{I420Buffer, VideoBuffer, VideoFrame, VideoRotation},
    video_source::{VideoResolution, native::NativeVideoSource},
};
use nokhwa::{
    Buffer, Camera,
    pixel_format::RgbAFormat,
    utils::{
        ApiBackend, CameraFormat, CameraIndex, CameraInfo, FrameFormat, RequestedFormat,
        RequestedFormatType,
    },
};

/// Resolution choices offered to people. The camera's closest mode is used.
pub const HEIGHTS: [u32; 3] = [480, 720, 1080];
pub const FRAME_RATES: [u32; 2] = [15, 30];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CameraDevice {
    pub name: String,
    /// The physical device: the system's unique ID (Windows, macOS) or its sysfs device
    /// (Linux). A list index can point at another device once one is unplugged.
    id: String,
    /// Nodes of this device, lowest first. Linux also lists a USB webcam's metadata-only
    /// node; `start` tries each until one delivers video.
    indexes: Vec<CameraIndex>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CameraOptions {
    pub height: u32,
    pub fps: u32,
}

impl Default for CameraOptions {
    fn default() -> Self {
        Self {
            height: 720,
            fps: 30,
        }
    }
}

impl CameraOptions {
    pub(crate) fn validate(self) -> Result<()> {
        ensure!(HEIGHTS.contains(&self.height), "invalid camera resolution");
        ensure!(FRAME_RATES.contains(&self.fps), "invalid camera frame rate");
        Ok(())
    }
}

// Nokhwa initializes COM only on the first thread that touches Media Foundation.
#[cfg(windows)]
fn init_com() {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    // Same apartment as nokhwa's own call; S_FALSE on a thread that already has it.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
}

#[cfg(not(windows))]
fn init_com() {}

/// macOS asks the person for camera access once; AVFoundation lists no cameras and opens
/// none until they allow it. Waits for their answer.
#[cfg(target_os = "macos")]
fn camera_access() -> Result<()> {
    if nokhwa::nokhwa_check() {
        return Ok(());
    }
    let (answer, answered) = mpsc::sync_channel(1);
    nokhwa::nokhwa_initialize(move |granted| {
        let _ = answer.try_send(granted);
    });
    let granted = answered
        .recv_timeout(Duration::from_secs(120))
        .unwrap_or(false);
    ensure!(
        granted,
        "camera access is off for RustTalk; allow it in System Settings, Privacy & Security, Camera"
    );
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn camera_access() -> Result<()> {
    Ok(())
}

/// Cameras with their system names, one entry per physical device in device order.
/// Blocks briefly; call off the UI thread.
pub fn list_cameras() -> Result<Vec<CameraDevice>> {
    camera_access()?;
    let found = std::thread::spawn(|| {
        init_com();
        nokhwa::query(ApiBackend::Auto)
    })
    .join()
    .map_err(|_| anyhow!("camera listing panicked"))??;
    Ok(group(found, |info| node_id(info.index(), &info.misc())))
}

/// The physical device behind a node. Windows and macOS give each device a unique ID;
/// V4L2 gives none, so Linux uses the sysfs device the node belongs to, which a webcam's
/// video and metadata nodes share.
fn node_id(index: &CameraIndex, misc: &str) -> String {
    #[cfg(target_os = "linux")]
    if let Ok(n) = index.as_index()
        && let Ok(path) = std::fs::canonicalize(format!("/sys/class/video4linux/video{n}/device"))
    {
        return path.to_string_lossy().into_owned();
    }
    #[cfg(not(target_os = "linux"))]
    if !misc.is_empty() {
        return misc.to_owned();
    }
    let _ = misc;
    index.to_string()
}

fn group(mut found: Vec<CameraInfo>, id_of: impl Fn(&CameraInfo) -> String) -> Vec<CameraDevice> {
    // V4L2 lists /dev/video* in directory order.
    found.sort_by_key(|info| info.index().as_index().unwrap_or(u32::MAX));
    let mut cameras: Vec<CameraDevice> = Vec::new();
    for info in found {
        let id = id_of(&info);
        // Open by the unique ID where the system takes one, never by a place in its list.
        let index = if cfg!(any(windows, target_os = "macos")) && !info.misc().is_empty() {
            CameraIndex::String(info.misc())
        } else {
            info.index().clone()
        };
        match cameras.iter_mut().find(|camera| camera.id == id) {
            Some(camera) => camera.indexes.push(index),
            None => cameras.push(CameraDevice {
                name: info.human_name(),
                id,
                indexes: vec![index],
            }),
        }
    }
    cameras
}

/// Devices this app has open, by ID, with the flag that stops their user.
static HELD: Mutex<Vec<(String, Arc<AtomicBool>)>> = Mutex::new(Vec::new());
static RELEASED: Condvar = Condvar::new();

/// How long opening a device waits for its previous user to let go: a read can't be
/// interrupted, so a stopped device stays open until its current read returns.
const RELEASE_WAIT: Duration = Duration::from_secs(3);

/// This app's hold on a device, dropped after the device is closed.
struct Hold(String);

impl Hold {
    fn take(id: &str, stop: &Arc<AtomicBool>) -> Result<Self> {
        let held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        ensure!(
            !held
                .iter()
                .any(|(h, stopping)| h == id && !stopping.load(Ordering::Relaxed)),
            "the device is already in use in this call"
        );
        let (mut held, waited) = RELEASED
            .wait_timeout_while(held, RELEASE_WAIT, |held| held.iter().any(|(h, _)| h == id))
            .unwrap_or_else(PoisonError::into_inner);
        ensure!(
            !waited.timed_out(),
            "the device is still closing; try again in a moment"
        );
        held.push((id.to_owned(), stop.clone()));
        Ok(Self(id.to_owned()))
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = held.iter().position(|(h, _)| *h == self.0) {
            held.swap_remove(at);
        }
        RELEASED.notify_all();
    }
}

impl CameraDevice {
    /// Open in this app and not being stopped, such as the camera on in the call.
    pub fn in_use(&self) -> bool {
        let held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        held.iter()
            .any(|(h, stopping)| *h == self.id && !stopping.load(Ordering::Relaxed))
    }
}

/// Open one node of `device` in the mode closest to `wanted`, then make sure it is
/// still that device before any frame is read.
fn open_node(
    device: &str,
    index: CameraIndex,
    wanted: CameraOptions,
) -> Result<(Camera, Vec<CameraFormat>)> {
    #[cfg(target_os = "macos")]
    let formats =
        settable(nokhwa_bindings_macos::AVCaptureDevice::new(&index)?.supported_formats()?);
    let mut camera = Camera::new(index, RequestedFormat::new::<RgbAFormat>(FIRST_REQUEST))?;
    ensure!(
        node_id(camera.index(), &camera.info().misc()) == device,
        "another device took this one's place"
    );
    #[cfg(not(target_os = "macos"))]
    let formats = camera.compatible_camera_formats()?;
    let format = pick(&formats, wanted).context("device offers no usable mode")?;
    camera.set_camera_requset(RequestedFormat::with_formats(
        RequestedFormatType::Exact(format),
        &[format.format()],
    ))?;
    camera.open_stream()?;
    Ok((camera, formats))
}

// shortcut: nokhwa 0.10's AVFoundation backend has three bugs worked around here. Its
// mode list (`compatible_camera_formats`) filters out the camera's own pixel format and is
// always empty, so modes come from its bindings instead. It lists both ends of each frame
// rate range but can only set the top one, so a 15 fps choice runs at the range's top. And
// with no request it opens the first listed mode, a range bottom, which fails. Replace it
// with direct AVFoundation calls if a camera still misbehaves.
#[cfg(target_os = "macos")]
const FIRST_REQUEST: RequestedFormatType = RequestedFormatType::AbsoluteHighestFrameRate;
#[cfg(not(target_os = "macos"))]
const FIRST_REQUEST: RequestedFormatType = RequestedFormatType::None;

/// The fastest rate of each size and pixel format: the top of its range, which is the only
/// rate nokhwa can set on macOS.
#[cfg(target_os = "macos")]
fn settable(formats: Vec<CameraFormat>) -> Vec<CameraFormat> {
    let fastest = |of: &CameraFormat| {
        formats
            .iter()
            .filter(|f| f.resolution() == of.resolution() && f.format() == of.format())
            .map(CameraFormat::frame_rate)
            .max()
    };
    formats
        .iter()
        .copied()
        .filter(|f| fastest(f) == Some(f.frame_rate()))
        .collect()
}

/// The closest mode in height, then one that reaches the frame rate, then the one closest
/// to 16:9. Uncompressed wins ties.
fn pick(formats: &[CameraFormat], options: CameraOptions) -> Option<CameraFormat> {
    formats.iter().copied().min_by_key(|format| {
        let resolution = format.resolution();
        (
            resolution.height_y.abs_diff(options.height),
            options.fps.saturating_sub(format.frame_rate()),
            format.frame_rate().abs_diff(options.fps),
            resolution.width_x.abs_diff(resolution.height_y * 16 / 9),
            format.format() == FrameFormat::MJPEG,
        )
    })
}

pub type RgbaImage = image::RgbaImage;

fn to_rgba(frame: &Buffer) -> Result<RgbaImage> {
    Ok(match frame.source_frame_format() {
        // Pure-Rust JPEG; nokhwa's own MJPEG decoder needs a C library.
        FrameFormat::MJPEG => {
            image::load_from_memory_with_format(frame.buffer(), image::ImageFormat::Jpeg)?
                .into_rgba8()
        }
        _ => frame.decode_image::<RgbAFormat>()?,
    })
}

fn to_i420(frame: &Buffer) -> Result<(I420Buffer, RgbaImage)> {
    let rgba = to_rgba(frame)?;
    Ok((
        rgba_to_i420(rgba.width(), rgba.height(), rgba.as_raw())?,
        rgba,
    ))
}

/// A running camera. Dropping it stops capture and releases the device.
pub struct CameraCapture {
    pub source: NativeVideoSource,
    /// Width, height and frame rate the camera delivers.
    pub mode: (u32, u32, u32),
    /// Entries of `HEIGHTS` this camera offers.
    pub heights: Vec<u32>,
    preview: Arc<Mutex<Option<RgbaImage>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl CameraCapture {
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Stop capture without waiting. The handle finishes once the device is released;
    /// join it before opening the camera again.
    pub fn stop(mut self) -> JoinHandle<()> {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().expect("capture thread")
    }

    /// The newest frame since the last call, for a local preview.
    pub fn take_preview(&self) -> Option<RgbaImage> {
        self.preview.lock().ok()?.take()
    }
}

impl Drop for CameraCapture {
    fn drop(&mut self) {
        // The thread exits after its current frame; joining would block the caller.
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// First frame size, delivered mode, and offered `HEIGHTS`.
type Opened = (VideoResolution, (u32, u32, u32), Vec<u32>);

/// Open a camera in the closest supported mode and wait for its first frame. Blocks for up
/// to 8 seconds: call off the UI thread, inside a Tokio runtime context (LiveKit's source
/// needs one).
pub fn start(device: CameraDevice, options: CameraOptions) -> Result<CameraCapture> {
    options.validate()?;
    camera_access()?;
    let (ready, opened) = mpsc::sync_channel::<Result<Opened>>(1);
    let (give, take) = mpsc::sync_channel::<NativeVideoSource>(1);
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let preview = Arc::new(Mutex::new(None));
    let latest = preview.clone();
    let thread = std::thread::Builder::new()
        .name("camera".into())
        .spawn(move || {
            init_com();
            let _hold = match Hold::take(&device.id, &stopped) {
                Ok(hold) => hold,
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return;
                }
            };
            let open = |index: CameraIndex| -> Result<(Camera, I420Buffer, Opened)> {
                let (mut camera, formats) = open_node(&device.id, index, options)?;
                let (first, rgba) = to_i420(&camera.frame()?)?;
                *latest.lock().expect("preview lock") = Some(rgba);
                let size = VideoResolution {
                    width: first.width(),
                    height: first.height(),
                };
                let format = camera.camera_format();
                let heights = HEIGHTS
                    .into_iter()
                    .filter(|h| formats.iter().any(|f| f.resolution().height_y == *h))
                    .collect();
                let mode = (format.width(), format.height(), format.frame_rate());
                Ok((camera, first, (size, mode, heights)))
            };
            let mut opened = Err(anyhow!("camera has no device node"));
            for index in device.indexes.clone() {
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                opened = open(index);
                match &opened {
                    Ok(_) => break,
                    Err(error) => {
                        tracing::debug!(error = %format_args!("{error:#}"), "camera node unusable")
                    }
                }
            }
            let (mut camera, first, opened) = match opened {
                Ok(opened) => opened,
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return;
                }
            };
            if ready.send(Ok(opened)).is_err() {
                return;
            }
            let Ok(source) = take.recv() else {
                return;
            };
            source.capture_frame(&VideoFrame::new(VideoRotation::VideoRotation0, first));
            let mut failures = 0;
            while !stopped.load(Ordering::Relaxed) {
                match camera
                    .frame()
                    .map_err(anyhow::Error::from)
                    .and_then(|f| to_i420(&f))
                {
                    Ok((frame, rgba)) => {
                        failures = 0;
                        source
                            .capture_frame(&VideoFrame::new(VideoRotation::VideoRotation0, frame));
                        if let Ok(mut slot) = latest.lock() {
                            *slot = Some(rgba);
                        }
                    }
                    // Webcams send the odd corrupt frame; only a run of them ends capture.
                    Err(error) if failures < 30 => {
                        failures += 1;
                        tracing::debug!(%error, "skipped camera frame");
                    }
                    Err(error) => {
                        tracing::warn!(%error, "camera capture ended");
                        break;
                    }
                }
            }
            if let Err(error) = camera.stop_stream() {
                tracing::warn!(%error, "could not stop camera");
            }
        })?;
    let (size, mode, heights) = match opened.recv_timeout(Duration::from_secs(8)) {
        Ok(opened) => opened?,
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            anyhow::bail!("camera thread ended before supplying video")
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            stop.store(true, Ordering::Relaxed);
            anyhow::bail!("timed out waiting for the first camera frame")
        }
    };
    let source = NativeVideoSource::new(size, false);
    give.send(source.clone())?;
    Ok(CameraCapture {
        source,
        mode,
        heights,
        preview,
        stop,
        thread: Some(thread),
    })
}

impl CameraDevice {
    /// A device by name only, for tests of other crates: it never opens.
    pub fn named(name: &str) -> Self {
        Self {
            name: name.into(),
            id: name.into(),
            indexes: Vec::new(),
        }
    }
}

/// A camera or capture card shared as a screen: its thread, stopped when dropped.
pub(crate) struct DeviceShare {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
    last_frame: Arc<Mutex<Instant>>,
}

/// A device that sends no frame for this long ends its share: a read can't time out,
/// so a capture card that lost its signal would otherwise look live forever.
const STALL: Duration = Duration::from_secs(10);

impl DeviceShare {
    pub(crate) fn is_finished(&self) -> bool {
        self.thread.is_finished()
            || self
                .last_frame
                .lock()
                .is_ok_and(|last| last.elapsed() > STALL)
    }
}

impl Drop for DeviceShare {
    fn drop(&mut self) {
        // The thread closes the device once its current read returns; opening the
        // device again waits for that.
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Open `device` in the mode closest to the screen share's options (capture cards
/// offer 60 FPS, so these are not limited to the camera's choices) and send its
/// frames as screen frames, in RGBA. The first frame comes later; an error ends `frames`.
pub(crate) fn share_as_screen(
    device: CameraDevice,
    options: crate::screen::ScreenOptions,
) -> Result<(
    String,
    tokio::sync::watch::Receiver<Option<crate::screen::BgraFrame>>,
    DeviceShare,
)> {
    camera_access()?;
    let wanted = CameraOptions {
        height: options.max_height.unwrap_or(2160),
        fps: options.fps,
    };
    let (output, frames) = tokio::sync::watch::channel(None);
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let last_frame = Arc::new(Mutex::new(Instant::now()));
    let latest = last_frame.clone();
    let name = device.name.clone();
    let thread = std::thread::Builder::new()
        .name("device share".into())
        .spawn(move || {
            init_com();
            let _hold = match Hold::take(&device.id, &stopped) {
                Ok(hold) => hold,
                Err(error) => {
                    tracing::warn!(error = %format_args!("{error:#}"), "could not open the device to share");
                    return;
                }
            };
            let mut camera = None;
            let mut last = None;
            for index in device.indexes {
                match open_node(&device.id, index, wanted) {
                    Ok((opened, _)) => {
                        camera = Some(opened);
                        break;
                    }
                    Err(error) => {
                        tracing::debug!(error = %format_args!("{error:#}"), "device node unusable");
                        last = Some(error);
                    }
                }
            }
            let Some(mut camera) = camera else {
                let error = last.map(|e| format!("{e:#}")).unwrap_or_default();
                tracing::warn!(%error, "could not open the device to share");
                return;
            };
            let mut failures = 0;
            while !stopped.load(Ordering::Relaxed) && !output.is_closed() {
                match camera
                    .frame()
                    .map_err(anyhow::Error::from)
                    .and_then(|f| to_rgba(&f))
                {
                    Ok(rgba) => {
                        failures = 0;
                        if let Ok(mut last) = latest.lock() {
                            *last = Instant::now();
                        }
                        let (width, height) = rgba.dimensions();
                        let _ = output.send(Some(crate::screen::BgraFrame {
                            width,
                            height,
                            pixels: rgba.into_raw(),
                        }));
                    }
                    Err(error) if failures < 30 => {
                        failures += 1;
                        tracing::debug!(%error, "skipped device frame");
                    }
                    Err(error) => {
                        tracing::warn!(%error, "device share ended");
                        break;
                    }
                }
            }
            if let Err(error) = camera.stop_stream() {
                tracing::warn!(%error, "could not stop the shared device");
            }
        })?;
    Ok((
        name,
        frames,
        DeviceShare {
            stop,
            thread,
            last_frame,
        },
    ))
}

#[cfg(test)]
mod tests {
    use nokhwa::utils::Resolution;

    use super::*;

    #[test]
    fn groups_nodes_by_physical_device() {
        let node = |name, index| CameraInfo::new(name, "", "", CameraIndex::Index(index));
        // Two identical cards stay apart; a webcam's metadata node joins its video node.
        let usb = |info: &CameraInfo| match info.index().as_index().unwrap() {
            0 | 3 => "usb-1".to_owned(),
            n => format!("usb-{n}"),
        };
        let cameras = group(
            vec![
                node("Cam", 3),
                node("Other", 2),
                node("Cam", 0),
                node("Cam", 5),
            ],
            usb,
        );
        let listed: Vec<_> = cameras
            .iter()
            .map(|camera| (camera.name.as_str(), camera.indexes.clone()))
            .collect();
        let index = CameraIndex::Index;
        assert_eq!(
            listed,
            [
                ("Cam", vec![index(0), index(3)]),
                ("Other", vec![index(2)]),
                ("Cam", vec![index(5)])
            ]
        );
    }

    #[test]
    fn a_device_opens_again_once_released() {
        let id = "hold test device";
        let device = CameraDevice::named(id);
        let stop = Arc::new(AtomicBool::new(false));
        let first = Hold::take(id, &stop).unwrap();
        assert!(device.in_use());
        // In use and not stopping: refused at once.
        assert!(Hold::take(id, &Arc::default()).is_err());
        // Stopping: no longer offered, and opening waits for the release.
        stop.store(true, Ordering::Relaxed);
        assert!(!device.in_use());
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(first);
        });
        let second = Hold::take(id, &Arc::default()).unwrap();
        release.join().unwrap();
        assert!(device.in_use());
        drop(second);
        assert!(!device.in_use());
    }

    #[test]
    fn picks_the_closest_mode() {
        let mode = |w, h, format, fps| CameraFormat::new(Resolution::new(w, h), format, fps);
        let formats = [
            mode(640, 480, FrameFormat::YUYV, 30),
            mode(1280, 720, FrameFormat::YUYV, 10),
            mode(1280, 720, FrameFormat::MJPEG, 30),
            mode(1920, 1080, FrameFormat::MJPEG, 30),
            mode(1440, 1080, FrameFormat::YUYV, 30),
        ];
        let want = |height, fps| pick(&formats, CameraOptions { height, fps }).unwrap();
        assert_eq!(want(720, 30), formats[2]);
        assert_eq!(want(720, 15), formats[2]);
        assert_eq!(want(480, 15), formats[0]);
        assert_eq!(want(1080, 15), formats[3]);
        let wide = [formats[4], formats[3]];
        assert_eq!(
            pick(
                &wide,
                CameraOptions {
                    height: 1080,
                    fps: 30
                }
            ),
            Some(formats[3])
        );
        let slow = [formats[1]];
        assert_eq!(pick(&slow, CameraOptions::default()), Some(formats[1]));
        assert_eq!(pick(&[], CameraOptions::default()), None);
        assert!(
            CameraOptions {
                height: 360,
                fps: 30
            }
            .validate()
            .is_err()
        );
        assert!(
            CameraOptions {
                height: 720,
                fps: 60
            }
            .validate()
            .is_err()
        );
    }
}
