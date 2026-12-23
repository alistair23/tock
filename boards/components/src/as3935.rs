// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2026.

//! Components for the AS3935 Franklin Lightning Sensor.
//! <https://cdn.sparkfun.com/assets/learn_tutorials/9/2/1/AS3935_Datasheet_EN_v2.pdf>
//!
//! Uses a SPI Interface.
//!
//! Usage
//! -----
//! ```rust
//!     let as3935 = components::as3935::As3935Component::new(
//!         mux_spi,
//!         &peripherals.gpio_port[AS3935_CS_PIN],
//!         &peripherals.gpio_port[AS3935_IRQ_PIN],
//!         mux_alarm,
//!         capsules_extra::as3935::Environment::Outdoor,
//!     )
//!     .finalize(components::as3935_component_static!(
//!         apollo3::stimer::STimer<'static>,
//!         apollo3::iom::Iom<'static>,
//!     ));
//! ```

use capsules_core::virtualizers::virtual_alarm::{MuxAlarm, VirtualMuxAlarm};
use capsules_core::virtualizers::virtual_spi::{MuxSpiMaster, VirtualSpiMasterDevice};
use capsules_extra::as3935::{As3935, BUFFER_SIZE, Environment};
use core::mem::MaybeUninit;
use kernel::component::Component;
use kernel::hil::gpio;
use kernel::hil::spi::{self, SpiMasterDevice};
use kernel::hil::time::{self, Alarm};

// Setup static space for the objects.
#[macro_export]
macro_rules! as3935_component_static {
    ($A:ty, $S:ty $(,)?) => {{
        let spi_device = kernel::static_buf!(
            capsules_core::virtualizers::virtual_spi::VirtualSpiMasterDevice<'static, $S>
        );
        let tx_buffer = kernel::static_buf!([u8; capsules_extra::as3935::BUFFER_SIZE]);
        let rx_buffer = kernel::static_buf!([u8; capsules_extra::as3935::BUFFER_SIZE]);
        let as3935 = kernel::static_buf!(
            capsules_extra::as3935::As3935<
                'static,
                capsules_core::virtualizers::virtual_spi::VirtualSpiMasterDevice<'static, $S>,
                capsules_core::virtualizers::virtual_alarm::VirtualMuxAlarm<'static, $A>,
            >
        );
        let alarm = kernel::static_buf!(
            capsules_core::virtualizers::virtual_alarm::VirtualMuxAlarm<'static, $A>
        );

        (spi_device, tx_buffer, rx_buffer, as3935, alarm)
    }};
}

pub type As3935ComponentType<A, S> = capsules_extra::as3935::As3935<'static, S, A>;

pub struct As3935Component<
    A: 'static + time::Alarm<'static>,
    S: 'static + spi::SpiMaster<'static>,
    CS: spi::cs::IntoChipSelect<S::ChipSelect, spi::cs::ActiveLow>,
> {
    spi_mux: &'static MuxSpiMaster<'static, S>,
    chip_select: CS,
    interrupt_pin: &'static dyn gpio::InterruptPin<'static>,
    alarm_mux: &'static MuxAlarm<'static, A>,
    environment: Environment,
}

impl<
    A: 'static + time::Alarm<'static>,
    S: 'static + spi::SpiMaster<'static>,
    CS: spi::cs::IntoChipSelect<S::ChipSelect, spi::cs::ActiveLow>,
> As3935Component<A, S, CS>
{
    pub fn new(
        spi_mux: &'static MuxSpiMaster<'static, S>,
        chip_select: CS,
        interrupt_pin: &'static dyn gpio::InterruptPin<'static>,
        alarm_mux: &'static MuxAlarm<'static, A>,
        environment: Environment,
    ) -> Self {
        As3935Component {
            spi_mux,
            chip_select,
            interrupt_pin,
            alarm_mux,
            environment,
        }
    }
}

impl<
    A: 'static + time::Alarm<'static>,
    S: 'static + spi::SpiMaster<'static>,
    CS: spi::cs::IntoChipSelect<S::ChipSelect, spi::cs::ActiveLow>,
> Component for As3935Component<A, S, CS>
{
    type StaticInput = (
        &'static mut MaybeUninit<VirtualSpiMasterDevice<'static, S>>,
        &'static mut MaybeUninit<[u8; BUFFER_SIZE]>,
        &'static mut MaybeUninit<[u8; BUFFER_SIZE]>,
        &'static mut MaybeUninit<
            As3935<'static, VirtualSpiMasterDevice<'static, S>, VirtualMuxAlarm<'static, A>>,
        >,
        &'static mut MaybeUninit<VirtualMuxAlarm<'static, A>>,
    );
    type Output =
        &'static As3935<'static, VirtualSpiMasterDevice<'static, S>, VirtualMuxAlarm<'static, A>>;

    fn finalize(self, s: Self::StaticInput) -> Self::Output {
        let spi_device = s.0.write(VirtualSpiMasterDevice::new(
            self.spi_mux,
            self.chip_select.into_cs(),
        ));
        spi_device.setup();
        let tx_buffer = s.1.write([0; BUFFER_SIZE]);
        let rx_buffer = s.2.write([0; BUFFER_SIZE]);
        let alarm = s.4.write(VirtualMuxAlarm::new(self.alarm_mux));
        alarm.setup();

        let as3935 = s.3.write(As3935::new(
            spi_device,
            self.interrupt_pin,
            alarm,
            tx_buffer,
            rx_buffer,
            self.environment,
        ));

        alarm.set_alarm_client(as3935);
        spi_device.set_client(as3935);
        self.interrupt_pin.set_client(as3935);
        as3935.startup();
        as3935
    }
}
