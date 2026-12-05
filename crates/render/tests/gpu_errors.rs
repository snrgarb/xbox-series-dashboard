//! The device's error and device-lost handlers: they are installed with it, and the window's loop can ask whether
//! the device is gone rather than wgpu panicking on the shell's next frame.
use render::gpu;

#[test]
fn a_device_is_made_with_its_error_handlers_and_is_not_lost_yet() {
    let gpu = gpu::init(gpu::instance(None), None);
    assert!(!gpu.lost());
}
