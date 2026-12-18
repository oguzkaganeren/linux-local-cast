use crate::protocol::RemoteInputEvent;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const SYN_REPORT: u16 = 0x00;

const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_HWHEEL: u16 = 0x06;
const REL_WHEEL: u16 = 0x08;

const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;

const BUS_USB: u16 = 0x03;

const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const UI_DEV_SETUP: libc::c_ulong = 0x405c5503;
const UI_SET_EVBIT: libc::c_ulong = 0x40045564;
const UI_SET_KEYBIT: libc::c_ulong = 0x40045565;
const UI_SET_RELBIT: libc::c_ulong = 0x40045566;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct InputEvent {
    time: libc::timeval,
    type_: u16,
    code: u16,
    value: i32,
}

/// Virtual Linux `/dev/uinput` mouse + keyboard device driven by Android TV / tablet remote input.
pub struct VirtualRemoteInput {
    file: File,
}

impl VirtualRemoteInput {
    pub fn create() -> io::Result<Self> {
        #[cfg(not(target_os = "linux"))]
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "uinput remote mouse/keyboard is only supported on Linux",
            ));
        }

        #[cfg(target_os = "linux")]
        {
            let file = OpenOptions::new().write(true).open("/dev/uinput")?;
            let fd = file.as_raw_fd();

            let ioctl_int = |req: libc::c_ulong, val: u16| -> io::Result<()> {
                let rc = unsafe { libc::ioctl(fd, req, val as libc::c_int) };
                if rc < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            };

            ioctl_int(UI_SET_EVBIT, EV_KEY)?;
            ioctl_int(UI_SET_EVBIT, EV_REL)?;

            // Relative mouse axes & scroll wheels
            for rel in [REL_X, REL_Y, REL_WHEEL, REL_HWHEEL] {
                ioctl_int(UI_SET_RELBIT, rel)?;
            }

            // Mouse buttons
            for btn in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE] {
                ioctl_int(UI_SET_KEYBIT, btn)?;
            }

            // Standard Linux evdev keyboard keys (KEY_ESC=1 .. KEY_COMPOSE=127 + media/nav)
            for keycode in 1u16..=248u16 {
                let _ = ioctl_int(UI_SET_KEYBIT, keycode);
            }

            let mut name = [0u8; 80];
            let label = b"LocalCast Remote Mouse & Keyboard";
            name[..label.len()].copy_from_slice(label);
            let setup = UinputSetup {
                id: InputId {
                    bustype: BUS_USB,
                    vendor: 0x1d6b,  // Linux Foundation
                    product: 0x0104, // Multifunction Composite Gadget
                    version: 0x0100,
                },
                name,
                ff_effects_max: 0,
            };

            let rc = unsafe { libc::ioctl(fd, UI_DEV_SETUP, &setup) };
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }
            let rc = unsafe { libc::ioctl(fd, UI_DEV_CREATE) };
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }

            log::info!("Created Linux /dev/uinput virtual remote mouse & keyboard");
            Ok(Self { file })
        }
    }

    pub fn apply_event(&mut self, event: RemoteInputEvent) -> io::Result<()> {
        let mut events: Vec<InputEvent> = Vec::with_capacity(4);
        let push = |list: &mut Vec<InputEvent>, type_: u16, code: u16, value: i32| {
            list.push(InputEvent {
                time: libc::timeval {
                    tv_sec: 0,
                    tv_usec: 0,
                },
                type_,
                code,
                value,
            });
        };

        match event {
            RemoteInputEvent::MouseMove { dx, dy } => {
                if dx != 0 {
                    push(&mut events, EV_REL, REL_X, dx as i32);
                }
                if dy != 0 {
                    push(&mut events, EV_REL, REL_Y, dy as i32);
                }
            }
            RemoteInputEvent::MouseButton { button, pressed } => {
                let code = match button {
                    1 => BTN_LEFT,
                    2 => BTN_RIGHT,
                    3 => BTN_MIDDLE,
                    _ => return Ok(()),
                };
                push(&mut events, EV_KEY, code, if pressed { 1 } else { 0 });
            }
            RemoteInputEvent::MouseScroll { dy, dx } => {
                if dy != 0 {
                    push(&mut events, EV_REL, REL_WHEEL, dy as i32);
                }
                if dx != 0 {
                    push(&mut events, EV_REL, REL_HWHEEL, dx as i32);
                }
            }
            RemoteInputEvent::Key {
                linux_keycode,
                pressed,
            } => {
                if (1..=248).contains(&linux_keycode) {
                    push(
                        &mut events,
                        EV_KEY,
                        linux_keycode,
                        if pressed { 1 } else { 0 },
                    );
                }
            }
        }

        if !events.is_empty() {
            push(&mut events, EV_SYN, SYN_REPORT, 0);
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    events.as_ptr() as *const u8,
                    events.len() * std::mem::size_of::<InputEvent>(),
                )
            };
            self.file.write_all(bytes)?;
        }
        Ok(())
    }
}

impl Drop for VirtualRemoteInput {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        unsafe {
            let _ = libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY);
        }
        log::info!("Destroyed virtual remote mouse & keyboard");
    }
}
