//! Firmware updates on the board: which slot runs, whether its image is on trial, and writing
//! the other one (`espion_ota`). One owner of the flash, [`Updater`], in the management service.
//!
//! What writes it needs a [`Quiet`]: the LEDs, the boost, the camera and core 1 are off. Only an
//! image on trial is confirmed or given up without one: its stream has not started.

use embassy_net::IpEndpoint;
use embassy_time::{Duration, Instant};
use esp_storage::{FlashStorage, FlashStorageError};
use espion_core1::stall;
use espion_ota::otadata::{self, OtaData, State};
use espion_ota::transfer::{self, Transfer};
use espion_ota::{Flash, Sector, image, layout};
use espion_proto::mgmt::{self, OtherSlot, Refusal};
use sha2::{Digest, Sha256};
use static_cell::ConstStaticCell;

use crate::quiet::Quiet;
use crate::report::Verdict;
use crate::{boost, check, fault, keep, power, watchdog};

include!(concat!(env!("OUT_DIR"), "/bootloader.rs"));

/// The project an image has to name.
const PROJECT: &str = env!("CARGO_PKG_NAME");
/// An update without data for this long is dropped.
const TRANSFER_TIMEOUT: Duration = Duration::from_millis(mgmt::TRANSFER_TIMEOUT_MS as u64);

/// The flash as `espion_ota` uses it. Core 1 is stalled while a sector is erased or written.
struct Nor(FlashStorage<'static>);

impl Nor {
    fn new(flash: esp_hal::peripherals::FLASH<'static>) -> Self {
        // SAFETY: `erase` and `write` stall core 1, so it fetches nothing from the flash meanwhile.
        // The driver would park it through an interrupt, which core 1 never takes
        // (`espion_core1`), and wait for ever.
        Self(unsafe { FlashStorage::new(flash).multicore_ignore() })
    }
}

impl Flash for Nor {
    type Error = FlashStorageError;

    fn read(&mut self, at: u32, buf: &mut [u8]) -> Result<(), Self::Error> {
        self.0.read_nor(at, buf)
    }

    fn erase(&mut self, at: u32) -> Result<(), Self::Error> {
        let _core1 = stall();
        self.0.erase(at, at + espion_ota::SECTOR as u32)
    }

    fn write(&mut self, at: u32, bytes: &[u8]) -> Result<(), Self::Error> {
        let _core1 = stall();
        self.0.write_nor(at, bytes)
    }
}

/// An update under way.
struct Active {
    transfer: Transfer,
    /// Address and port: two updates from one computer are two senders.
    from: IpEndpoint,
    last: Instant,
    _quiet: Quiet,
}

/// What a host's request for an update comes to ([`Updater::begin`]).
pub enum Begin {
    /// This update is under way: written up to here.
    Resume(u32),
    /// A new one, for [`Updater::start`].
    Start(Transfer),
}

/// The owner of the flash.
pub struct Updater {
    nor: Nor,
    running: usize,
    /// What the other slot holds, read at boot and after each change: a status request reads no
    /// flash while core 1 works.
    other: OtherSlot,
    updatable: bool,
    active: Option<Active>,
    sector: &'static mut Sector,
}

/// SHA-256 of this image's ELF file, which espflash puts in the application descriptor. Read as
/// volatile: to the compiler the descriptor still holds the zeros it was built with.
pub fn build() -> [u8; 32] {
    let sha = core::ptr::from_ref(crate::ESP_APP_DESC.app_elf_sha256());
    // SAFETY: a static of this image.
    unsafe { sha.read_volatile() }
}

/// The flash address the image runs from: the flash MMU's entry of the first page mapped
/// (checked on the board from both slots).
fn running_from() -> u32 {
    /// `SPI_MEM_C_MMU_ITEM_INDEX` and `_CONTENT` of the flash's controller.
    const INDEX: *mut u32 = 0x5008_C380 as *mut u32;
    const CONTENT: *const u32 = 0x5008_C37C as *const u32;
    critical_section::with(|_| {
        // SAFETY: selects and reads an MMU entry; changes no mapping.
        unsafe {
            INDEX.write_volatile(0);
            (CONTENT.read_volatile() & 0xFF) << 16
        }
    })
}

static SECTOR: ConstStaticCell<Sector> = ConstStaticCell::new(Sector([0xFF; espion_ota::SECTOR]));

impl Updater {
    /// At boot: finds the slot that runs, puts an unconfirmed image on trial, and gives up one
    /// that keeps crashing. Logs `ota.layout`.
    #[allow(
        clippy::large_stack_frames,
        reason = "once at boot, on the main task; the lint adds up locals that are never live together"
    )]
    pub fn boot(flash: esp_hal::peripherals::FLASH<'static>, kept: &keep::Boot) -> Self {
        let mut u = Self {
            nor: Nor::new(flash),
            running: 0,
            other: OtherSlot::Empty,
            updatable: false,
            active: None,
            sector: SECTOR.take(),
        };
        let slot = layout::slot_at(running_from());
        u.running = slot.unwrap_or(0);
        let table = layout::table_matches(&mut u.nor).unwrap_or(false) && !fault::wrong_table();
        let bootloader = u.bootloader_matches().unwrap_or(false);
        // The slot found holds this very image: a wrong guess would overwrite it.
        let own = slot.is_some_and(|s| u.build_in(s) == Some(build()));
        u.updatable = table && bootloader && own;
        // On trial whether it can be updated or not: one that can't is given up. An image that does
        // not find itself was built for another layout: a record that awaits confirmation is its.
        let trial = OtaData::read(&mut u.nor)
            .is_ok_and(|d| d.is_pending(u.running) || (!own && d.is_pending(1 - u.running)));
        if trial {
            watchdog::begin_trial();
        }
        let b = build();
        check!(
            Verdict::of(u.updatable),
            "ota.layout",
            "-",
            "slot {}, {}, build {:02x}{:02x}{:02x}{:02x}, {} crash restarts in a row; partition table {}, bootloader {}, own image in its slot {}",
            u.running,
            if trial {
                "not confirmed yet"
            } else {
                "confirmed"
            },
            b[0],
            b[1],
            b[2],
            b[3],
            kept.crashes.crashes,
            ok(table),
            ok(bootloader),
            ok(own),
        );
        if kept.crashes.is_loop() && !trial && u.updatable {
            keep::clear_crashes();
            match otadata::select_previous(&mut u.nor, u.running, true) {
                Ok(()) => {
                    log::error!(
                        "ota: {} crash restarts in a row, back to the previous image",
                        kept.crashes.crashes
                    );
                    crate::logs::flush_usb();
                    esp_hal::system::software_reset()
                }
                Err(_) => {
                    log::error!("ota: this image keeps crashing, and there is no previous one")
                }
            }
        }
        u.look();
        u
    }

    /// The bootloader is `firmware/bootloader`'s: the same bytes but for the flash settings
    /// espflash writes into the header (bytes 2 and 3) and the hash over them at the end.
    fn bootloader_matches(&mut self) -> Result<bool, FlashStorageError> {
        let mut hash = Sha256::new();
        for at in (0..BOOTLOADER_LEN).step_by(espion_ota::SECTOR) {
            let len = ((BOOTLOADER_LEN - at) as usize).min(espion_ota::SECTOR);
            let bytes = &mut self.sector.0[..len.next_multiple_of(4)];
            self.nor.read(layout::BOOTLOADER + at, bytes)?;
            if at == 0 {
                bytes[2..4].fill(0);
            }
            hash.update(&bytes[..len]);
        }
        Ok(hash.finalize()[..] == BOOTLOADER_SHA256)
    }

    /// The build in `slot`, if there is an image.
    fn build_in(&mut self, slot: usize) -> Option<[u8; 32]> {
        let head = &mut self.sector.0[..image::HEAD];
        self.nor.read(layout::SLOTS[slot], head).ok()?;
        image::describe(head).map(|d| d.build)
    }

    pub fn running(&self) -> usize {
        self.running
    }

    pub fn updatable(&self) -> bool {
        self.updatable
    }

    /// What the other slot holds.
    pub fn other(&self) -> OtherSlot {
        self.other
    }

    /// Reads what the other slot holds. Selected but not running: the bootloader found it damaged.
    fn look(&mut self) {
        self.other = match OtaData::read(&mut self.nor)
            .ok()
            .and_then(|d| d.state_of(1 - self.running))
        {
            Some(State::Valid | State::Undefined) => OtherSlot::Confirmed,
            Some(_) => OtherSlot::Dropped,
            None => OtherSlot::Empty,
        };
    }

    /// Checks a request for an update. Changes nothing but the time of one under way.
    pub fn begin(
        &mut self,
        from: IpEndpoint,
        size: u32,
        sha256: &[u8; 32],
    ) -> Result<Begin, Refusal> {
        if !self.updatable {
            return Err(Refusal::Layout);
        }
        if watchdog::trial_left().is_some() {
            return Err(Refusal::Unconfirmed);
        }
        if let Some(a) = &mut self.active
            && a.last.elapsed() < TRANSFER_TIMEOUT
        {
            if a.from != from {
                return Err(Refusal::Busy);
            }
            if a.transfer.is(size, sha256) {
                a.last = Instant::now();
                return Ok(Begin::Resume(a.transfer.next()));
            }
        }
        Transfer::new::<FlashStorageError>(1 - self.running, size, *sha256)
            .map(Begin::Start)
            .map_err(refusal)
    }

    /// Starts the update [`begin`](Self::begin) let through.
    pub fn start(
        &mut self,
        from: IpEndpoint,
        transfer: Transfer,
        quiet: Quiet,
    ) -> Result<(), Refusal> {
        self.active = None;
        let prepared = otadata::prepare(&mut self.nor, self.running);
        self.look();
        prepared.map_err(ota_refusal)?;
        log::info!(
            "ota: update of slot {} started; camera, LEDs and boost off until the restart",
            1 - self.running
        );
        self.active = Some(Active {
            transfer,
            from,
            last: Instant::now(),
            _quiet: quiet,
        });
        Ok(())
    }

    /// Takes a chunk; the new end of what is written once its sector is.
    pub fn data(
        &mut self,
        from: IpEndpoint,
        offset: u32,
        bytes: &[u8],
    ) -> Result<Option<u32>, Refusal> {
        let a = self
            .active
            .as_mut()
            .filter(|a| a.from == from)
            .ok_or(Refusal::Order)?;
        a.last = Instant::now();
        let result = a
            .transfer
            .data(&mut self.nor, self.sector, PROJECT, offset, bytes);
        result.map_err(|e| {
            if !matches!(e, transfer::Error::Order) {
                log::error!("ota: update stopped at {offset}: {e:?}");
                self.active = None;
            }
            refusal(e)
        })
    }

    /// Checks what was written and selects it for the next start. An image that is not good has to
    /// be sent again from the start.
    pub fn finish(&mut self, from: IpEndpoint) -> Result<(), Refusal> {
        let a = self
            .active
            .take_if(|a| a.from == from)
            .ok_or(Refusal::Order)?;
        a.transfer.verify(&mut self.nor, self.sector).map_err(|e| {
            log::error!("ota: the image in flash is not good: {e:?}");
            refusal(e)
        })?;
        otadata::select_new(&mut self.nor, self.running).map_err(ota_refusal)?;
        log::info!(
            "ota: slot {} written and checked, restarting into it",
            1 - self.running
        );
        Ok(())
    }

    /// Confirms the running image. Confirming it again is no error.
    pub fn confirm(&mut self) -> Result<(), Refusal> {
        match watchdog::trial_left() {
            None => return Ok(()),
            // Too late: the restart is on its way.
            Some(0) => return Err(Refusal::Stale),
            Some(_) => {}
        }
        if !self.updatable {
            return Err(Refusal::Layout);
        }
        // Usually off: the boost may then start afterwards, without another restart. Nothing can
        // start it during the write, which holds the only executor.
        if !boost::all_off() {
            power::force_off();
        }
        let confirmed = otadata::confirm(&mut self.nor, self.running);
        self.look();
        confirmed.map_err(ota_refusal)?;
        watchdog::end_trial();
        log::info!("ota: slot {} confirmed", self.running);
        Ok(())
    }

    /// Gives up the running image, on trial.
    pub fn reject(&mut self) -> Result<(), Refusal> {
        if watchdog::trial_left().is_none() {
            return Err(Refusal::Stale);
        }
        power::force_off();
        otadata::reject(&mut self.nor, self.running).map_err(ota_refusal)?;
        keep::gave_up("given up by the host");
        Ok(())
    }

    /// Whether [`previous`](Self::previous) would go ahead. Changes nothing.
    pub fn may_go_back(&self) -> Result<(), Refusal> {
        if !self.updatable {
            return Err(Refusal::Layout);
        }
        if watchdog::trial_left().is_some() {
            return Err(Refusal::Unconfirmed);
        }
        if self.other != OtherSlot::Confirmed {
            return Err(Refusal::NoPrevious);
        }
        Ok(())
    }

    /// Selects the previous image for the next start, on trial.
    pub fn previous(&mut self, _quiet: &Quiet) -> Result<(), Refusal> {
        self.may_go_back()?;
        otadata::select_previous(&mut self.nor, self.running, false).map_err(ota_refusal)
    }
}

fn ok(b: bool) -> &'static str {
    if b { "ok" } else { "WRONG" }
}

fn refusal(e: transfer::Error<FlashStorageError>) -> Refusal {
    match e {
        transfer::Error::Flash(_) => Refusal::Flash,
        transfer::Error::Size => Refusal::Size,
        transfer::Error::Image => Refusal::Image,
        transfer::Error::Order => Refusal::Order,
        transfer::Error::Hash => Refusal::Hash,
    }
}

fn ota_refusal(e: otadata::Error<FlashStorageError>) -> Refusal {
    match e {
        otadata::Error::Flash(_) => Refusal::Flash,
        otadata::Error::NotPending => Refusal::Stale,
        otadata::Error::Unconfirmed => Refusal::Unconfirmed,
        otadata::Error::NoPrevious => Refusal::NoPrevious,
    }
}
