//! Adapter and device set-up, shared by the window and the offscreen mode.
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use wgpu::{Backends, Instance, InstanceDescriptor, PowerPreference, RequestAdapterOptions};

pub struct Gpu {
    pub instance: Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    /// Set when the device is lost: the window's loop reads it and ends, where wgpu would otherwise panic.
    lost: Arc<AtomicBool>,
}

impl Gpu {
    /// Whether the device was lost: the window's loop reads it every turn, and ends so that the next start can make
    /// the device again.
    pub fn lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }
}

/// Which kind of error a count is kept for, so a flood of one is logged at 1, 2, 4, 8, ... rather than every frame.
const OUT_OF_MEMORY: usize = 0;
const VALIDATION: usize = 1;
const INTERNAL: usize = 2;

/// Whether a device-lost reason means the device is really gone. `Destroyed` is what wgpu reports when the device
/// was dropped on a normal exit (or after an offscreen frame), so it must not flag a loss nor end the window's loop.
fn device_is_lost(reason: wgpu::DeviceLostReason) -> bool {
    reason != wgpu::DeviceLostReason::Destroyed
}

/// Catches what wgpu would panic on: errors no error scope handled are logged when their count is a power of two
/// (1, 2, 4, 8, ...), with the latest message, and a lost device is logged and flagged for the window's loop to act
/// on. A shell's one bad frame must not end it.
fn catch_errors(device: &wgpu::Device, lost: &Arc<AtomicBool>) {
    let said = Arc::new([AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)]);
    device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
        let (kind, at) = match &error {
            wgpu::Error::OutOfMemory { .. } => ("out of memory", OUT_OF_MEMORY),
            wgpu::Error::Validation { .. } => ("validation", VALIDATION),
            wgpu::Error::Internal { .. } => ("internal", INTERNAL),
        };
        let count = said[at].fetch_add(1, Ordering::SeqCst) + 1;
        // Again at 2, 4, 8, ...: a flood of one kind does not fill the log, and a later different error of that
        // kind is still seen, with its message.
        if count.is_power_of_two() {
            eprintln!("gpu: ERROR: {kind} (error {count} of this kind): {error}");
        }
    }));
    let lost = lost.clone();
    device.set_device_lost_callback(move |reason, message| {
        if !device_is_lost(reason) {
            eprintln!("gpu: the device was destroyed (a normal exit), not lost: {message}");
            return;
        }
        lost.store(true, Ordering::SeqCst);
        eprintln!("gpu: ERROR: the device was lost ({reason:?}): {message}");
    });
}

/// Configures `surface` from `config` inside error scopes for out-of-memory, internal and validation errors, so a
/// refused swap chain comes back as a message rather than an uncaptured error that would panic. Home's window and
/// the Overlay's and Toast strip's swap chains all go through it.
pub fn configure_surface(
    gpu: &Gpu,
    surface: &wgpu::Surface<'_>,
    config: &wgpu::SurfaceConfiguration,
) -> Option<String> {
    let filters = [wgpu::ErrorFilter::OutOfMemory, wgpu::ErrorFilter::Internal, wgpu::ErrorFilter::Validation];
    let scopes = filters.map(|filter| gpu.device.push_error_scope(filter));
    surface.configure(&gpu.device, config);
    // Popped in the reverse of the order they were pushed in.
    let mut errors = Vec::new();
    for scope in scopes.into_iter().rev() {
        if let Some(error) = pollster::block_on(scope.pop()) {
            errors.push(error.to_string());
        }
    }
    (!errors.is_empty()).then(|| errors.join("; "))
}

/// DX12 on Windows, Vulkan elsewhere.
fn preferred_backends() -> Backends {
    if cfg!(windows) {
        Backends::DX12
    } else {
        Backends::VULKAN
    }
}

pub fn instance(display: Option<Box<dyn wgpu::wgt::WgpuHasDisplayHandle>>) -> Instance {
    let mut desc = InstanceDescriptor::new_without_display_handle();
    desc.backends = preferred_backends();
    desc.display = display;
    Instance::new(desc)
}

/// The best adapter for `surface` (none when offscreen). Where the real GPU can't be had, as in a session with no
/// desktop, falls back to a software adapter (WARP, lavapipe) and then to any adapter of any backend.
pub fn init(instance: Instance, surface: Option<&wgpu::Surface<'_>>) -> Gpu {
    let request = |instance: &Instance, fallback: bool| {
        pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
            power_preference: PowerPreference::HighPerformance,
            force_fallback_adapter: fallback,
            compatible_surface: surface,
            ..Default::default()
        }))
    };
    let (instance, adapter) = match request(&instance, false) {
        Ok(a) => (instance, a),
        Err(e) => {
            eprintln!("no hardware adapter ({e}); trying a software one");
            match request(&instance, true) {
                Ok(a) => (instance, a),
                Err(e) => {
                    eprintln!("no software adapter on the preferred backend ({e}); trying any backend");
                    let mut desc = InstanceDescriptor::new_without_display_handle();
                    desc.backends = Backends::all();
                    let any = Instance::new(desc);
                    let adapter = pollster::block_on(any.enumerate_adapters(Backends::all()))
                        .into_iter()
                        .next()
                        .expect("no GPU adapter of any kind");
                    (any, adapter)
                }
            }
        }
    };
    let info = adapter.get_info();
    eprintln!(
        "adapter: {} ({:?}, {:?}, driver {} {})",
        info.name, info.backend, info.device_type, info.driver, info.driver_info
    );
    let (device, queue) = pollster::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor { label: Some("home"), ..Default::default() }),
    )
    .expect("request device");
    let lost = Arc::new(AtomicBool::new(false));
    catch_errors(&device, &lost);
    Gpu { instance, adapter, device, queue, lost }
}

#[cfg(test)]
mod tests {
    use super::device_is_lost;

    #[test]
    fn a_destroyed_device_is_not_a_lost_one() {
        // wgpu 30 has two reasons: `Destroyed` is the device being dropped on a normal exit (or after an offscreen
        // frame), and must not end a loop or log an error; anything else is a real loss.
        assert!(!device_is_lost(wgpu::DeviceLostReason::Destroyed), "dropped on a normal exit");
        assert!(device_is_lost(wgpu::DeviceLostReason::Unknown), "a driver reset or TDR");
    }
}
