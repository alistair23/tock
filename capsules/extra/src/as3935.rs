// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2026.

//! Driver for the ams AS3935 Franklin Lightning Sensor using the SPI bus.
//!
//! <https://cdn.sparkfun.com/assets/learn_tutorials/9/2/1/AS3935_Datasheet_EN_v2.pdf>
//!
//! The AS3935 detects lightning and estimates the distance to the head of the
//! storm. It signals events by driving its IRQ pin high, after which the
//! interrupt register must be read (which also clears the IRQ).
//!
//! The sensor is kept powered down until it is enabled. Enabling it powers
//! up the analog front end and calibrates the internal RC oscillators, as
//! required by the datasheet after every power down. Only lightning events
//! are reported; disturber events are masked and noise level events are
//! ignored. Failures while enabling the sensor are reported through
//! `LightningClient::lightning_detected` as an error.
//!
//! Usage
//! -----
//!
//! ```rust,ignore
//! let as3935 = components::as3935::As3935Component::new(
//!     mux_spi,
//!     &peripherals.gpio_port[AS3935_CS_PIN],
//!     &peripherals.gpio_port[AS3935_IRQ_PIN],
//!     mux_alarm,
//!     capsules_extra::as3935::Environment::Outdoor,
//! )
//! .finalize(components::as3935_component_static!(
//!     apollo3::stimer::STimer<'static>,
//!     apollo3::iom::Iom<'static>,
//! ));
//! ```

use core::cell::Cell;
use kernel::ErrorCode;
use kernel::hil::gpio;
use kernel::hil::sensors::{LightningClient, LightningDriver};
use kernel::hil::spi::{self, SpiMasterClient, SpiMasterDevice};
use kernel::hil::time::{Alarm, AlarmClient, ConvertTicks};
use kernel::utilities::cells::{OptionalCell, TakeCell};
use kernel::utilities::leasable_buffer::SubSliceMut;

/// Size of each of the transmit and receive buffers required by the driver.
///
/// This is large enough to send a command byte and then read the interrupt
/// register through to the distance register in one transfer.
pub const BUFFER_SIZE: usize = 6;

/// SPI clock rate. The datasheet allows up to 2 MHz, but the clock must not
/// be the antenna's 500 kHz resonant frequency.
const SPI_RATE: u32 = 2_000_000;

/// SPI command mode bits (B15:B14), placed above the 6 bit register address.
const SPI_WRITE: u8 = 0b00 << 6;
const SPI_READ: u8 = 0b01 << 6;
const SPI_ADDR_MASK: u8 = 0x3F;

/// AFE gain and power down register.
const REG_AFE_GAIN: u8 = 0x00;
/// Statistics, minimum number of lightning and spike rejection register.
const REG_LIGHTNING: u8 = 0x02;
/// Mask disturber, antenna tuning divider and interrupt register.
const REG_INTERRUPT: u8 = 0x03;
/// IRQ pin oscillator display and antenna tuning capacitor register.
const REG_DISPLAY: u8 = 0x08;
/// TRCO calibration status register. The SRCO status register follows it.
const REG_TRCO_CALIB: u8 = 0x3A;
/// Direct command: set all registers to their default values.
const CMD_PRESET_DEFAULT: u8 = 0x3C;
/// Direct command: calibrate the internal RC oscillators.
const CMD_CALIB_RCO: u8 = 0x3D;
/// Value written to a direct command register to trigger the command.
const DIRECT_COMMAND: u8 = 0x96;

const AFE_GB_INDOOR: u8 = 0b10010 << 1;
const AFE_GB_OUTDOOR: u8 = 0b01110 << 1;
const AFE_MASK: u8 = 0x3F;
const PWD: u8 = 1 << 0;
const MASK_DIST: u8 = 1 << 5;
const DISP_SRCO: u8 = 1 << 6;
const CALIB_NOK: u8 = 1 << 6;
const INT_MASK: u8 = 0x0F;
const INT_L: u8 = 0x08;
/// Interrupt value indicating that the distance estimation has changed, for
/// example because old events were purged from the statistics.
const INT_DISTANCE_CHANGED: u8 = 0x00;
/// REG0x02 default value (reserved bit 7, CL_STAT and SREJ of 2) with
/// MIN_NUM_LIGH set to 5. Requiring several strikes before the first
/// interrupt gives the distance estimation more data to work with.
const LIGHTNING_CONFIG: u8 = 0xC2 | (0b01 << 4);
/// Toggling CL_STAT high-low-high clears the lightning distance estimation
/// statistics.
const CL_STAT: u8 = 1 << 6;
const DISTANCE_MASK: u8 = 0x3F;
const DISTANCE_OUT_OF_RANGE: u8 = 0x3F;

/// Time to wait after the IRQ pin goes high before reading the interrupt
/// register, and to keep the SRCO displayed during calibration.
const WAIT_US: u32 = 2000;

/// The environment the sensor is used in, which selects the AFE gain. The
/// datasheet notes that setting this correctly is essential for accurate
/// detection.
#[derive(Clone, Copy, PartialEq)]
pub enum Environment {
    Indoor,
    Outdoor,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    /// Waiting for `startup()`.
    Uninit,
    /// Writing the preset default direct command.
    PresetDefault,
    /// Powering the sensor down after the preset.
    InitPowerDown,
    /// Reading back the AFE register to check the sensor is present.
    InitVerify,
    /// Powered down and not listening.
    Off,
    /// Powering the analog front end up.
    PowerUp,
    /// Masking disturber interrupts.
    MaskDisturber,
    /// Driving CL_STAT low to start clearing the statistics.
    ClearStatistics,
    /// Driving CL_STAT high again and setting the minimum number of
    /// lightning strikes.
    MinLightning,
    /// Writing the RC oscillator calibration direct command.
    CalibrateRco,
    /// Displaying the SRCO on the IRQ pin to complete calibration.
    DisplaySrco,
    /// Waiting with the SRCO displayed.
    CalibrationWait,
    /// Turning the SRCO display back off.
    HideSrco,
    /// Reading the calibration status registers.
    CheckCalibration,
    /// Listening for lightning.
    Listening,
    /// Waiting after an IRQ before reading the interrupt register.
    InterruptWait,
    /// Reading the interrupt and distance registers.
    ReadInterrupt,
    /// Powering the sensor down after being disabled.
    PowerDown,
    /// The sensor did not respond during initialisation.
    Broken,
}

pub struct As3935<'a, S: SpiMasterDevice<'a>, A: Alarm<'a>> {
    spi: &'a S,
    interrupt_pin: &'a dyn gpio::InterruptPin<'a>,
    alarm: &'a A,
    tx_buffer: TakeCell<'static, [u8]>,
    rx_buffer: TakeCell<'static, [u8]>,
    client: OptionalCell<&'a dyn LightningClient>,
    state: Cell<State>,
    afe_gain: u8,
}

impl<'a, S: SpiMasterDevice<'a>, A: Alarm<'a>> As3935<'a, S, A> {
    pub fn new(
        spi: &'a S,
        interrupt_pin: &'a dyn gpio::InterruptPin<'a>,
        alarm: &'a A,
        tx_buffer: &'static mut [u8],
        rx_buffer: &'static mut [u8],
        environment: Environment,
    ) -> Self {
        As3935 {
            spi,
            interrupt_pin,
            alarm,
            tx_buffer: TakeCell::new(tx_buffer),
            rx_buffer: TakeCell::new(rx_buffer),
            client: OptionalCell::empty(),
            state: Cell::new(State::Uninit),
            afe_gain: match environment {
                Environment::Indoor => AFE_GB_INDOOR,
                Environment::Outdoor => AFE_GB_OUTDOOR,
            },
        }
    }

    /// Configure the SPI bus, reset the sensor to its default configuration
    /// and power it down.
    pub fn startup(&self) {
        if self.state.get() != State::Uninit {
            return;
        }

        self.interrupt_pin.make_input();
        self.interrupt_pin.disable_interrupts();

        let ret = self
            .spi
            .configure(
                spi::ClockPolarity::IdleLow,
                spi::ClockPhase::SampleTrailing,
                SPI_RATE,
            )
            .and_then(|()| {
                self.write_register(CMD_PRESET_DEFAULT, DIRECT_COMMAND, State::PresetDefault)
            });
        if let Err(e) = ret {
            self.step_failed(e);
        }
    }

    fn write_register(&self, register: u8, value: u8, next: State) -> Result<(), ErrorCode> {
        let tx = self.tx_buffer.take().ok_or(ErrorCode::BUSY)?;
        tx[0] = SPI_WRITE | (register & SPI_ADDR_MASK);
        tx[1] = value;
        let mut tx = SubSliceMut::new(tx);
        tx.slice(..2);

        self.state.set(next);
        self.spi.read_write_bytes(tx, None).map_err(|(e, tx, _)| {
            self.tx_buffer.replace(tx.take());
            e
        })
    }

    /// Read `len` consecutive registers starting at `register`. The values
    /// are returned in the receive buffer starting at index 1.
    fn read_registers(&self, register: u8, len: usize, next: State) -> Result<(), ErrorCode> {
        let tx = self.tx_buffer.take().ok_or(ErrorCode::BUSY)?;
        let Some(rx) = self.rx_buffer.take() else {
            self.tx_buffer.replace(tx);
            return Err(ErrorCode::BUSY);
        };

        tx[0] = SPI_READ | (register & SPI_ADDR_MASK);
        tx[1..].fill(0);
        let mut tx = SubSliceMut::new(tx);
        tx.slice(..len + 1);
        let mut rx = SubSliceMut::new(rx);
        rx.slice(..len + 1);

        self.state.set(next);
        self.spi
            .read_write_bytes(tx, Some(rx))
            .map_err(|(e, tx, rx)| {
                self.tx_buffer.replace(tx.take());
                if let Some(rx) = rx {
                    self.rx_buffer.replace(rx.take());
                }
                e
            })
    }

    /// Handle a failed operation. The current state identifies the operation
    /// that failed. The buffers must already have been returned.
    fn step_failed(&self, error: ErrorCode) {
        match self.state.get() {
            State::Uninit | State::PresetDefault | State::InitPowerDown | State::InitVerify => {
                self.state.set(State::Broken);
            }
            State::PowerUp
            | State::MaskDisturber
            | State::ClearStatistics
            | State::MinLightning
            | State::CalibrateRco
            | State::DisplaySrco
            | State::CalibrationWait
            | State::HideSrco
            | State::CheckCalibration => {
                self.state.set(State::Off);
                self.client
                    .map(|client| client.lightning_detected(Err(error)));
            }
            State::Listening | State::InterruptWait | State::ReadInterrupt => {
                self.state.set(State::Listening);
                self.client
                    .map(|client| client.lightning_detected(Err(error)));
            }
            State::PowerDown | State::Off => self.state.set(State::Off),
            State::Broken => {}
        }
    }

    fn start_listening(&self) {
        self.state.set(State::Listening);
        self.interrupt_pin
            .enable_interrupts(gpio::InterruptEdge::RisingEdge);
    }
}

impl<'a, S: SpiMasterDevice<'a>, A: Alarm<'a>> LightningDriver<'a> for As3935<'a, S, A> {
    fn set_client(&self, client: &'a dyn LightningClient) {
        self.client.set(client);
    }

    fn enable(&self) -> Result<(), ErrorCode> {
        match self.state.get() {
            State::Off => {}
            State::Broken => return Err(ErrorCode::NODEVICE),
            State::Listening | State::InterruptWait | State::ReadInterrupt => {
                return Err(ErrorCode::ALREADY);
            }
            _ => return Err(ErrorCode::BUSY),
        }

        self.write_register(REG_AFE_GAIN, self.afe_gain, State::PowerUp)
            .inspect_err(|_| self.state.set(State::Off))
    }

    fn disable(&self) -> Result<(), ErrorCode> {
        match self.state.get() {
            State::Listening => {}
            State::Broken => return Err(ErrorCode::NODEVICE),
            State::Off => return Err(ErrorCode::ALREADY),
            _ => return Err(ErrorCode::BUSY),
        }

        self.interrupt_pin.disable_interrupts();
        self.write_register(REG_AFE_GAIN, self.afe_gain | PWD, State::PowerDown)
            .inspect_err(|_| self.start_listening())
    }
}

impl<'a, S: SpiMasterDevice<'a>, A: Alarm<'a>> SpiMasterClient for As3935<'a, S, A> {
    fn read_write_done(
        &self,
        write_buffer: SubSliceMut<'static, u8>,
        read_buffer: Option<SubSliceMut<'static, u8>>,
        status: Result<usize, ErrorCode>,
    ) {
        self.tx_buffer.replace(write_buffer.take());
        // Register values read in this transfer, starting at index 1.
        let mut rx = [0; BUFFER_SIZE];
        if let Some(read_buffer) = read_buffer {
            let read_buffer = read_buffer.take();
            rx.copy_from_slice(&read_buffer[..BUFFER_SIZE]);
            self.rx_buffer.replace(read_buffer);
        }

        if let Err(e) = status {
            self.step_failed(e);
            return;
        }

        let next = match self.state.get() {
            State::PresetDefault => {
                self.write_register(REG_AFE_GAIN, self.afe_gain | PWD, State::InitPowerDown)
            }
            State::InitPowerDown => self.read_registers(REG_AFE_GAIN, 1, State::InitVerify),
            State::InitVerify => {
                // A missing sensor does not make SPI transfers fail, so check
                // that the AFE register holds the value we just wrote.
                if rx[1] & AFE_MASK == self.afe_gain | PWD {
                    self.state.set(State::Off);
                    Ok(())
                } else {
                    Err(ErrorCode::NODEVICE)
                }
            }
            State::PowerDown => {
                self.state.set(State::Off);
                Ok(())
            }
            State::PowerUp => self.write_register(REG_INTERRUPT, MASK_DIST, State::MaskDisturber),
            State::MaskDisturber => self.write_register(
                REG_LIGHTNING,
                LIGHTNING_CONFIG & !CL_STAT,
                State::ClearStatistics,
            ),
            State::ClearStatistics => {
                self.write_register(REG_LIGHTNING, LIGHTNING_CONFIG, State::MinLightning)
            }
            State::MinLightning => {
                self.write_register(CMD_CALIB_RCO, DIRECT_COMMAND, State::CalibrateRco)
            }
            State::CalibrateRco => self.write_register(REG_DISPLAY, DISP_SRCO, State::DisplaySrco),
            State::DisplaySrco => {
                self.state.set(State::CalibrationWait);
                self.alarm
                    .set_alarm(self.alarm.now(), self.alarm.ticks_from_us(WAIT_US));
                Ok(())
            }
            State::HideSrco => self.read_registers(REG_TRCO_CALIB, 2, State::CheckCalibration),
            State::CheckCalibration => {
                if rx[1] & CALIB_NOK != 0 || rx[2] & CALIB_NOK != 0 {
                    Err(ErrorCode::FAIL)
                } else {
                    self.start_listening();
                    Ok(())
                }
            }
            State::ReadInterrupt => {
                // rx[1] is REG0x03 and rx[5] is REG0x07.
                let interrupt = rx[1] & INT_MASK;
                let distance = rx[5] & DISTANCE_MASK;

                self.start_listening();

                let distance = if distance == DISTANCE_OUT_OF_RANGE {
                    None
                } else {
                    Some(distance as u32)
                };
                match interrupt {
                    INT_L => {
                        self.client
                            .map(|client| client.lightning_detected(Ok(distance)));
                    }
                    INT_DISTANCE_CHANGED => {
                        self.client.map(|client| client.distance_changed(distance));
                    }
                    _ => {}
                }
                Ok(())
            }
            State::Uninit
            | State::Off
            | State::CalibrationWait
            | State::Listening
            | State::InterruptWait
            | State::Broken => Ok(()),
        };

        if let Err(e) = next {
            self.step_failed(e);
        }
    }
}

impl<'a, S: SpiMasterDevice<'a>, A: Alarm<'a>> AlarmClient for As3935<'a, S, A> {
    fn alarm(&self) {
        let next = match self.state.get() {
            State::CalibrationWait => self.write_register(REG_DISPLAY, 0, State::HideSrco),
            State::InterruptWait => {
                self.read_registers(REG_INTERRUPT, BUFFER_SIZE - 1, State::ReadInterrupt)
            }
            _ => Ok(()),
        };

        if let Err(e) = next {
            self.step_failed(e);
        }
    }
}

impl<'a, S: SpiMasterDevice<'a>, A: Alarm<'a>> gpio::Client for As3935<'a, S, A> {
    fn fired(&self) {
        // The IRQ pin stays high until the interrupt register is read, so
        // wait for the event to be handled before taking further interrupts.
        if self.state.get() == State::Listening {
            self.interrupt_pin.disable_interrupts();
            self.state.set(State::InterruptWait);
            self.alarm
                .set_alarm(self.alarm.now(), self.alarm.ticks_from_us(WAIT_US));
        }
    }
}
