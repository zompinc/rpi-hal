//! The USB controller as a USB device, for `embassy-usb`.
//!
//! The controller is a Synopsys DWC2 (core 2.80a) at `0x3F98_0000`, on the
//! Zero 2 W's micro-USB data port, so embassy's `embassy-usb-synopsys-otg`
//! drives it. [`driver`] powers it on, puts it in device mode and fills in
//! what it reports about itself (`usb_probe` prints it): a UTMI+ high-speed
//! PHY with an 8-bit interface, 4080 words of FIFO, eight IN endpoints with
//! dedicated transmit FIFOs. VBUS is the board's 5 V, so the session is
//! always valid.
//!
//! There is no interrupt handling yet: [`run_interrupts`] stands in for the
//! interrupt handler by polling, and must run alongside the USB stack.

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_usb_synopsys_otg::otg_v1::Otg;
use embassy_usb_synopsys_otg::{OtgInstance, PhyType};

pub use embassy_usb_synopsys_otg::Config;

use crate::{PERIPHERAL_BASE, mailbox};

const BASE: usize = PERIPHERAL_BASE + 0x98_0000;

/// Endpoints, control endpoint 0 included (`GHWCFG2` says 7 besides it).
pub const ENDPOINTS: usize = 8;
/// The controller's FIFO RAM, in 32-bit words (`GHWCFG3`).
const FIFO_DEPTH_WORDS: u16 = 4080;
/// Transmit FIFOs: one per IN endpoint (`GHWCFG4`, dedicated FIFO mode).
const TX_FIFOS: u8 = 8;
/// Receive FIFO words beyond the largest packet, for SETUP packets and
/// status: what embassy's STM32 driver reserves.
const EXTRA_RX_FIFO_WORDS: u16 = 30;
/// USB turnaround time for an 8-bit UTMI+ interface, as Linux's `dwc2` sets
/// it and the controller starts with.
const TURNAROUND: u8 = 9;

/// The driver for `embassy_usb::Builder`: embassy's, configured for this
/// controller by [`driver`].
pub type Driver<'d> = embassy_usb_synopsys_otg::Driver<'d>;

/// The driver's state, shared with [`run_interrupts`]. Keep it in a static.
pub type State = embassy_usb_synopsys_otg::StateStorage<ENDPOINTS>;

/// A new [`State`], for a static.
#[must_use]
pub const fn new_state() -> State {
    State::new(embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex::new())
}

/// The controller wouldn't come up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The firmware would not power the controller on.
    Power,
    /// The controller did not finish this step within 100 ms.
    Timeout(&'static str),
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Power => f.write_str("the firmware would not power the USB controller on"),
            Self::Timeout(step) => write!(f, "USB controller timed out: {step}"),
        }
    }
}

/// Waits up to 100 ms for `done`.
fn wait(step: &'static str, mut done: impl FnMut() -> bool) -> Result<(), Error> {
    let deadline = crate::timer::now_us() + 100_000;
    while !done() {
        if crate::timer::now_us() > deadline {
            return Err(Error::Timeout(step));
        }
    }
    Ok(())
}

impl core::error::Error for Error {}

fn regs() -> Otg {
    // SAFETY: the DWC2's register block, at its fixed address for the whole
    // program.
    #[allow(unsafe_code)]
    unsafe {
        Otg::from_ptr(BASE as *mut ())
    }
}

/// Powers the controller on, resets it into device mode and returns
/// embassy's driver for it, using `state` (shared with [`run_interrupts`])
/// and `ep_out_buffer` for received OUT packets, which must hold every OUT
/// endpoint's largest packet.
///
/// # Errors
///
/// [`Error::Power`] if the firmware would not power the controller on.
pub fn driver<'d>(
    state: &'d State,
    ep_out_buffer: &'d mut [u8],
    config: Config,
) -> Result<Driver<'d>, Error> {
    if !mailbox::set_power(mailbox::Device::Usb, true).map_err(|_| Error::Power)? {
        return Err(Error::Power);
    }
    let r = regs();

    // Core soft reset, once the AHB side is idle. CSRSTDONE is cleared by
    // writing it back as read.
    wait("AHB idle", || r.grstctl().read().ahbidl())?;
    r.grstctl().write(|w| w.set_csrst(true));
    wait("core soft reset", || {
        let grstctl = r.grstctl().read();
        !grstctl.csrst() || grstctl.csrstdone()
    })?;
    r.grstctl().modify(|w| w.set_csrst(false));

    // Device mode (the controller comes up forced to host) on the UTMI+ PHY's
    // 8-bit interface.
    r.gusbcfg().write(|w| {
        w.set_fdmod(true);
        w.set_physel(false);
        w.set_ulpi_utmi_sel(false);
        w.set_phyif(false);
        w.set_trdt(TURNAROUND);
    });
    wait("switch to device mode", || !r.gintsts().read().cmod())?;
    // No clock gating or power-down.
    r.pcgcctl().write(|w| w.0 = 0);

    let instance = OtgInstance {
        regs: r,
        state: state.as_state(),
        fifo_depth_words: FIFO_DEPTH_WORDS,
        extra_rx_fifo_words: EXTRA_RX_FIFO_WORDS,
        phy_type: PhyType::InternalHighSpeed,
        tx_fifo_count: TX_FIFOS,
        calculate_trdt_fn: |_| TURNAROUND,
    };
    let driver = Driver::new(ep_out_buffer, instance, config);
    READY.store(true, Ordering::Release);
    Ok(driver)
}

/// Set once [`driver`] has powered the controller on and set it up: until
/// then its registers must not be read, which can stall the bus.
static READY: AtomicBool = AtomicBool::new(false);

/// Does what the controller's interrupt handler would: services it whenever
/// it needs attention. Run it alongside the USB stack, for as long as the
/// device is in use. It waits for [`driver`] to have set the controller up,
/// so it can start first.
pub async fn run_interrupts(state: &'static State) -> ! {
    while !READY.load(Ordering::Acquire) {
        embassy_futures::yield_now().await;
    }
    let state = state.as_state();
    loop {
        // SAFETY: the driver is written for on_interrupt to run concurrently
        // with it, from an interrupt; between this task's awaits it is no
        // less ordered than that.
        #[allow(unsafe_code)]
        unsafe {
            embassy_usb_synopsys_otg::on_interrupt(regs(), &state);
        }
        embassy_futures::yield_now().await;
    }
}
