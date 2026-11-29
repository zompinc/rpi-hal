//! The Zero 2 W's WiFi chip (a BCM43430B0) through embassy's `cyw43`, over
//! the Arasan SDHCI ([`Sdhci`]).
//!
//! Bring-up takes two calls because `cyw43`'s runner must already be running
//! for the second: [`new`] powers the chip, loads its firmware and returns
//! the runner, which the caller spawns; [`init`] then loads the CLM and sets
//! the country.
//!
//! The firmware, CLM and NVRAM are Raspberry Pi's `brcmfmac43436-sdio.*`
//! files, passed in by the caller: they are redistributable but not this
//! crate's to ship. The NVRAM goes in as the chip takes it: the text file's
//! settings NUL-separated, an extra NUL at the end, padded with NULs to a
//! multiple of 4 bytes.

use aligned::{A4, Aligned};
use embassy_time::Timer;
use embedded_hal::{delay::DelayNs, digital::OutputPin};

use crate::{gpio, sdhci::Sdhci, timer};

/// The chip's power (`WL_REG_ON`), active-high.
const WL_ON: u8 = 41;
/// The 32 kHz sleep clock, on GPCLK2; the Bluetooth side uses it too.
const LPO_CLK: u8 = 43;

/// The SDIO clock that [`new`] uses unless told otherwise. Faster clocks
/// switch the card to high speed; 50 MHz fails `cyw43`'s bring-up here.
pub const SDIO_HZ: u32 = 25_000_000;

/// `cyw43`'s SDIO bus on this board.
pub type Bus = cyw43::SdioBus<Sdhci>;
/// `cyw43`'s runner on this board, which [`new`] returns for the caller to
/// spawn.
pub type Runner<'a> = cyw43::Runner<'a, Bus, cyw43::Cyw43430>;

/// Bring-up failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The firmware reported no base clock for the SDHCI.
    NoSdhciClock,
    /// `cyw43` could not bring the chip up.
    Cyw43,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::NoSdhciClock => "no SDHCI base clock",
            Self::Cyw43 => "cyw43 bring-up failed",
        })
    }
}

impl core::error::Error for Error {}

/// Powers the chip, starts `cyw43` with `firmware` and `nvram` at `sdio_hz`
/// ([`SDIO_HZ`] unless measuring), and returns its network device, control
/// handle and runner. Spawn the runner, then call [`init`].
///
/// Takes GPIO 34-39 (the SDHCI), 41 (power) and 43 (the sleep clock).
///
/// # Errors
///
/// The SDHCI has no clock, or `cyw43` failed to bring the chip up.
pub async fn new<'a, const N_RX: usize, const N_TX: usize>(
    state: &'a mut cyw43::State<N_RX, N_TX>,
    firmware: &Aligned<A4, [u8]>,
    nvram: &Aligned<A4, [u8]>,
    sdio_hz: u32,
) -> Result<(cyw43::NetDriver<'a>, cyw43::Control<'a>, Runner<'a>), Error> {
    // The 32 kHz sleep clock, then a power cycle through WL_ON.
    gpio::set_pull(LPO_CLK, gpio::Pull::None);
    gpio::set_function(LPO_CLK, gpio::Function::Alt0);
    let mut wl_on = gpio::Output::new(WL_ON);
    wl_on.set_low().ok();
    timer::Delay.delay_ms(20);
    wl_on.set_high().ok();
    Timer::after_millis(250).await;

    let bus = Sdhci::new().map_err(|_| Error::NoSdhciClock)?;
    cyw43::new_43430_sdio(state, bus, firmware, nvram, sdio_hz)
        .await
        .map_err(|_| Error::Cyw43)
}

/// Loads the CLM and sets the regulatory `country`. Needs the runner from
/// [`new`] running.
///
/// Raspberry Pi's CLM for this chip has no worldwide `XX` entry (its NVRAM
/// says `ccode=ALL`), so `cyw43`'s default country fails with `BCME_BADARG`:
/// name a real one, such as `cyw43::countries::UNITED_STATES`.
pub async fn init(
    control: &mut cyw43::Control<'_>,
    clm: &[u8],
    country: cyw43::countries::Country,
) {
    let mut config = cyw43::Config::default();
    config.country = country;
    control.init(clm, config).await;
}
