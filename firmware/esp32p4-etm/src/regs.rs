//! Register blocks, through the `esp32p4` 0.3 PAC (the version esp-hal 1.2.2 uses).

use esp32p4 as pac;

/// `HP_SYS_CLKRST` (0x500E_6000): clock gates, clock sources and resets.
pub(crate) fn clkrst() -> &'static pac::hp_sys_clkrst::RegisterBlock {
    // SAFETY: the PAC's fixed MMIO address of the block; the reference is to device memory
    // that lives for the whole program and is only accessed through volatile register methods.
    unsafe { &*pac::HP_SYS_CLKRST::ptr() }
}

/// `SOC_ETM` (0x500D_5000).
pub(crate) fn soc_etm() -> &'static pac::soc_etm::RegisterBlock {
    // SAFETY: as in `clkrst`.
    unsafe { &*pac::SOC_ETM::ptr() }
}

/// `GPIO_EXT` (0x500E_0F00), named `GPIO_SD` in the PAC: sigma-delta, glitch filters and the
/// GPIO ETM event and task channels.
pub(crate) fn gpio_ext() -> &'static pac::gpio_sd::RegisterBlock {
    // SAFETY: as in `clkrst`.
    unsafe { &*pac::GPIO_SD::ptr() }
}

/// `IO_MUX` (0x500E_1000).
pub(crate) fn io_mux() -> &'static pac::io_mux::RegisterBlock {
    // SAFETY: as in `clkrst`.
    unsafe { &*pac::IO_MUX::ptr() }
}

/// `TIMG1` (`TIMERG1`).
pub(crate) fn timg1() -> &'static pac::timg0::RegisterBlock {
    // SAFETY: as in `clkrst`.
    unsafe { &*pac::TIMG1::ptr() }
}

/// `SYSTIMER`.
pub(crate) fn systimer() -> &'static pac::systimer::RegisterBlock {
    // SAFETY: as in `clkrst`.
    unsafe { &*pac::SYSTIMER::ptr() }
}
