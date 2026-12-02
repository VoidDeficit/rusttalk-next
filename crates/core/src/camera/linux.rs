//! V4L2 capture with a read timeout, so a stopped or stalled device releases its
//! handle. nokhwa's V4L2 backend cannot set the stream timeout, so this reads the
//! device directly and returns the same `Buffer` the rest of the camera code uses.

use std::{
    io,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result, anyhow, bail};
use nokhwa::{
    Buffer,
    utils::{CameraFormat, CameraIndex, CameraInfo, FrameFormat, Resolution},
};
use v4l::{
    Device, Format, FourCC,
    buffer::Type,
    frameinterval::FrameIntervalEnum,
    io::{mmap::Stream, traits::CaptureStream},
    video::{Capture, capture::Parameters},
};

use super::FRAME_WAIT;

/// A V4L2 device and its open stream. The stream owns a reference to the device's
/// file handle, so stopping it always closes our own fd, never another thread's.
pub(super) struct LinuxCamera {
    device: Arc<Mutex<Device>>,
    stream: Option<Stream<'static>>,
    format: CameraFormat,
    info: CameraInfo,
    stride: u32,
}

impl LinuxCamera {
    pub(super) fn new(index: &CameraIndex) -> Result<Self> {
        let number = index.as_index().context("V4L2 needs a device number")?;
        let device = Device::new(number as usize).context("open the camera device")?;
        let current = device.format().context("read the camera format")?;
        let format = camera_format(&current)?;
        let info = CameraInfo::new(&format!("Camera {number}"), "V4L2", "", index.clone());
        Ok(Self {
            device: Arc::new(Mutex::new(device)),
            stream: None,
            format,
            info,
            stride: current.stride,
        })
    }

    pub(super) fn info(&self) -> &CameraInfo {
        &self.info
    }

    pub(super) fn format(&self) -> CameraFormat {
        self.format
    }

    pub(super) fn formats(&mut self) -> Result<Vec<CameraFormat>> {
        let device = self.device.lock().unwrap_or_else(PoisonError::into_inner);
        let mut formats = Vec::new();
        for description in device.enum_formats().context("list camera formats")? {
            let Some(format) = fourcc_to_format(description.fourcc) else {
                continue;
            };
            for size in device
                .enum_framesizes(description.fourcc)
                .context("list camera sizes")?
            {
                for size in size.size.to_discrete() {
                    let rates = device
                        .enum_frameintervals(description.fourcc, size.width, size.height)
                        .map(|intervals| {
                            intervals
                                .into_iter()
                                .filter_map(|interval| match interval.interval {
                                    FrameIntervalEnum::Discrete(time) => (time.numerator > 0)
                                        .then_some(time.denominator / time.numerator),
                                    FrameIntervalEnum::Stepwise(step) => (step.max.numerator > 0)
                                        .then_some(step.max.denominator / step.max.numerator),
                                })
                                .filter(|fps| *fps > 0)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    if rates.is_empty() {
                        formats.push(CameraFormat::new(
                            Resolution::new(size.width, size.height),
                            format,
                            30,
                        ));
                    } else {
                        for fps in rates {
                            formats.push(CameraFormat::new(
                                Resolution::new(size.width, size.height),
                                format,
                                fps,
                            ));
                        }
                    }
                }
            }
        }
        formats.sort_by_key(|format| {
            (
                format.resolution().width_x,
                format.resolution().height_y,
                format.frame_rate(),
                format.format(),
            )
        });
        formats.dedup();
        Ok(formats)
    }

    pub(super) fn set_format(&mut self, wanted: CameraFormat) -> Result<()> {
        let fourcc = format_to_fourcc(wanted.format()).context("unsupported camera format")?;
        let device = self.device.lock().unwrap_or_else(PoisonError::into_inner);
        let actual = device
            .set_format(&Format::new(
                wanted.resolution().width_x,
                wanted.resolution().height_y,
                fourcc,
            ))
            .context("set the camera format")?;
        // The driver may keep its own rate; the format is what matters for frames.
        let _ = device.set_params(&Parameters::with_fps(wanted.frame_rate()));
        self.format = camera_format(&actual)?;
        self.stride = actual.stride;
        Ok(())
    }

    pub(super) fn open_stream(&mut self) -> Result<()> {
        let device = self.device.lock().unwrap_or_else(PoisonError::into_inner);
        let mut stream = Stream::new(&device, Type::VideoCapture).context("open camera stream")?;
        stream.set_timeout(FRAME_WAIT);
        self.stream = Some(stream);
        Ok(())
    }

    /// The next frame, or `None` once `stopped`. A timed-out read returns to this
    /// loop, so Stop is seen even when the device sends no frames.
    pub(super) fn frame(&mut self, stopped: &AtomicBool) -> Result<Option<Buffer>> {
        let format = self.format;
        let stride = self.stride;
        loop {
            if stopped.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let Some(stream) = self.stream.as_mut() else {
                bail!("camera stream is not open");
            };
            match stream.next() {
                Ok((data, meta)) => {
                    let bytes = tighten(data, meta.bytesused as usize, format, stride);
                    return Ok(Some(Buffer::new(
                        format.resolution(),
                        &bytes,
                        format.format(),
                    )));
                }
                Err(error) if error.kind() == io::ErrorKind::TimedOut => continue,
                Err(error) => return Err(error).context("read a camera frame"),
            }
        }
    }

    pub(super) fn stop_stream(&mut self) {
        self.stream = None;
    }
}

/// Copy a frame into its tightly packed bytes: V4L2 pads each row to `stride`.
fn tighten(data: &[u8], used: usize, format: CameraFormat, stride: u32) -> Vec<u8> {
    let used = used.min(data.len());
    let resolution = format.resolution();
    let row_bytes = match format.format() {
        FrameFormat::MJPEG => return data[..used].to_vec(),
        FrameFormat::YUYV => resolution.width_x * 2,
        FrameFormat::RAWRGB | FrameFormat::RAWBGR => resolution.width_x * 3,
        FrameFormat::NV12 | FrameFormat::GRAY => resolution.width_x,
    };
    if stride <= row_bytes || format.format() == FrameFormat::NV12 {
        return data[..used].to_vec();
    }
    let rows = resolution.height_y as usize;
    let mut packed = Vec::with_capacity(row_bytes as usize * rows);
    for line in 0..rows {
        let start = line * stride as usize;
        let end = (start + row_bytes as usize).min(used);
        if start >= end {
            break;
        }
        packed.extend_from_slice(&data[start..end]);
    }
    packed
}

fn camera_format(format: &Format) -> Result<CameraFormat> {
    let frame = fourcc_to_format(format.fourcc)
        .ok_or_else(|| anyhow!("camera format {} is not supported", format.fourcc))?;
    Ok(CameraFormat::new(
        Resolution::new(format.width, format.height),
        frame,
        30,
    ))
}

fn fourcc_to_format(fourcc: FourCC) -> Option<FrameFormat> {
    match &fourcc.repr {
        b"YUYV" => Some(FrameFormat::YUYV),
        b"MJPG" => Some(FrameFormat::MJPEG),
        b"GRAY" => Some(FrameFormat::GRAY),
        b"RGB3" => Some(FrameFormat::RAWRGB),
        b"BGR3" => Some(FrameFormat::RAWBGR),
        b"NV12" => Some(FrameFormat::NV12),
        _ => None,
    }
}

fn format_to_fourcc(format: FrameFormat) -> Option<FourCC> {
    Some(match format {
        FrameFormat::MJPEG => FourCC::new(b"MJPG"),
        FrameFormat::YUYV => FourCC::new(b"YUYV"),
        FrameFormat::GRAY => FourCC::new(b"GRAY"),
        FrameFormat::RAWRGB => FourCC::new(b"RGB3"),
        FrameFormat::RAWBGR => FourCC::new(b"BGR3"),
        FrameFormat::NV12 => FourCC::new(b"NV12"),
    })
}
