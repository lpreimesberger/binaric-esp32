//! The USB serial port. Log text and replies go through the same `Sender`, each as one whole
//! message, so neither can end up inside the other.

use core::cell::RefCell;
use critical_section::Mutex;
use esp_hal::Blocking;
use esp_hal::peripherals::{GPIO19, GPIO20, USB_DEVICE};
use esp_hal::time::Duration;
use esp_hal::usb::usb_serial_jtag::{
    Config, TxConfig, UsbSerialJtag, UsbSerialJtagRx, UsbSerialJtagTx,
};
use firmware_logic::port::{Line, Sender, Wire};
use kernel_core::proto::{MAX_FRAME, encode_frame};

struct Port {
    rx: UsbSerialJtagRx<'static, Blocking>,
    tx: Tx,
    sender: Sender,
}
struct Tx(UsbSerialJtagTx<'static, Blocking>);

static PORT: Mutex<RefCell<Option<Port>>> = Mutex::new(RefCell::new(None));

pub fn start(usb: USB_DEVICE<'static>, dp: GPIO20<'static>, dm: GPIO19<'static>) {
    // No waiting in the driver: `Sender` decides how long to wait.
    let config = Config::default().with_tx(TxConfig::default().with_timeout(Duration::ZERO));
    let Ok(usb) = UsbSerialJtag::new(usb, dp, dm, config) else {
        return; // these pins are wired to the port inside the chip
    };
    let (rx, tx) = usb.split();
    let port = Port {
        rx,
        tx: Tx(tx),
        sender: Sender::new(),
    };
    critical_section::with(|cs| PORT.borrow_ref_mut(cs).replace(port));
}

impl Wire for Tx {
    fn write(&mut self, bytes: &[u8]) -> usize {
        self.0.write(bytes).unwrap_or(0)
    }
    fn flush(&mut self) -> bool {
        self.0.try_flush()
    }
    fn now_ms(&mut self) -> u64 {
        crate::sys::sample() // a PC that takes text slowly must not break off a hold
    }
}

/// The next byte from the PC, if there is one.
pub fn read() -> Option<u8> {
    critical_section::with(|cs| {
        let mut byte = [0];
        let mut port = PORT.borrow_ref_mut(cs);
        let n = port.as_mut()?.rx.read_buffered(&mut byte).ok()?;
        (n == 1).then_some(byte[0])
    })
}

fn send(bytes: &[u8]) {
    critical_section::with(|cs| {
        // Borrowed already only if this is a panic inside of here.
        if let Ok(mut port) = PORT.borrow(cs).try_borrow_mut()
            && let Some(p) = port.as_mut()
        {
            p.sender.send(&mut p.tx, bytes);
        }
    });
}

/// Sends one frame. A PC that does not take it asks again.
pub fn reply(frame: &mut [u8; MAX_FRAME], kind: u8, id: u8, payload: &[u8]) {
    if let Ok(n) = encode_frame(frame, kind, id, payload) {
        send(&frame[..n]);
    }
}

pub fn log_line(args: core::fmt::Arguments) {
    send(Line::new(args).as_bytes());
}

/// Like `println!`, but one line of plain ASCII, and it never waits long.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::usb::log_line(format_args!($($arg)*)) };
}
