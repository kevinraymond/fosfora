//! The output streams: NDI, the virtual camera, Spout and Syphon.
//!
//! A build carries the streams its platform and features allow. A command for
//! a stream this build lacks does nothing; the interface draws no controls for
//! one.

use super::UiCommand;
use crate::app::App;
use crate::gpu::types::OutputResolution;

/// One of the output streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Ndi,
    /// The v4l2 loopback device on Linux.
    VirtualCamera,
    Spout,
    Syphon,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OutputCommand {
    /// Switch a stream on or off.
    SetEnabled(Stream, bool),
    /// Rename the NDI source, the Spout sender or the Syphon server, save the
    /// stream's settings and restart it. The virtual camera has no name.
    Name(Stream, String),
    /// Change a stream's frame size, save its settings and restart it.
    Resolution(Stream, OutputResolution),
    /// Whether NDI's alpha channel follows the picture's brightness.
    NdiAlphaFromLuma(bool),
    /// The loopback device the virtual camera writes to; `None` takes the
    /// first one found.
    VirtualCameraDevice(Option<String>),
    #[cfg(all(target_os = "linux", feature = "v4l2"))]
    VirtualCameraFormat(crate::v4l2::types::V4l2PixelFormat),
    /// Look for loopback devices again.
    VirtualCameraRescan,
}

impl From<OutputCommand> for UiCommand {
    fn from(c: OutputCommand) -> Self {
        UiCommand::Output(c)
    }
}

pub(super) fn apply(app: &mut App, command: OutputCommand) {
    match command {
        OutputCommand::NdiAlphaFromLuma(on) => ndi_alpha_from_luma(app, on),
        OutputCommand::SetEnabled(stream, _)
        | OutputCommand::Name(stream, _)
        | OutputCommand::Resolution(stream, _) => match stream {
            Stream::Ndi => ndi(app, command),
            Stream::VirtualCamera => virtual_camera(app, command),
            Stream::Spout => spout(app, command),
            Stream::Syphon => syphon(app, command),
        },
        other => virtual_camera(app, other),
    }
}

/// The handler of a stream with a name: `$field` on the app, `$name` in its
/// settings, built where `$cfg` holds and empty elsewhere.
macro_rules! named_stream {
    ($handler:ident, $field:ident, $name:ident, $cfg:meta) => {
        #[cfg($cfg)]
        fn $handler(app: &mut App, command: OutputCommand) {
            let (width, height) = app.render_size();
            match command {
                OutputCommand::SetEnabled(_, on) => {
                    app.$field
                        .set_enabled(on, &app.gpu.device, app.gpu.format, width, height);
                    return;
                }
                OutputCommand::Name(_, name) => app.$field.config.$name = name,
                OutputCommand::Resolution(_, resolution) => {
                    app.$field.config.resolution = resolution;
                }
                _ => return,
            }
            app.$field.config.save();
            app.$field
                .restart(&app.gpu.device, app.gpu.format, width, height);
        }

        #[cfg(not($cfg))]
        fn $handler(_: &mut App, _: OutputCommand) {}
    };
}

named_stream!(ndi, ndi, source_name, feature = "ndi");
named_stream!(
    spout,
    spout,
    sender_name,
    all(target_os = "windows", feature = "spout")
);
named_stream!(
    syphon,
    syphon,
    server_name,
    all(target_os = "macos", feature = "syphon")
);

#[cfg(feature = "ndi")]
fn ndi_alpha_from_luma(app: &mut App, on: bool) {
    app.ndi.config.alpha_from_luma = on;
    app.ndi.config.save();
}

#[cfg(not(feature = "ndi"))]
fn ndi_alpha_from_luma(_: &mut App, _: bool) {}

#[cfg(all(target_os = "linux", feature = "v4l2"))]
fn virtual_camera(app: &mut App, command: OutputCommand) {
    let (width, height) = app.render_size();
    match command {
        OutputCommand::SetEnabled(_, on) => {
            app.v4l2
                .set_enabled(on, &app.gpu.device, app.gpu.format, width, height);
            return;
        }
        OutputCommand::VirtualCameraRescan => {
            app.v4l2.refresh_devices();
            return;
        }
        OutputCommand::Resolution(_, resolution) => app.v4l2.config.resolution = resolution,
        OutputCommand::VirtualCameraDevice(path) => app.v4l2.config.device_path = path,
        OutputCommand::VirtualCameraFormat(format) => app.v4l2.config.pixel_format = format,
        _ => return,
    }
    app.v4l2.config.save();
    app.v4l2
        .restart(&app.gpu.device, app.gpu.format, width, height);
}

#[cfg(not(all(target_os = "linux", feature = "v4l2")))]
fn virtual_camera(_: &mut App, _: OutputCommand) {}
