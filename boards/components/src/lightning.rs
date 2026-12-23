// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2026.

//! Component for any lightning sensor.
//!
//! Usage
//! -----
//! ```rust
//!     let lightning = components::lightning::LightningComponent::new(
//!           board_kernel,
//!           capsules_extra::lightning::DRIVER_NUM,
//!           as3935,
//!           create_capability!(capabilities::MemoryAllocationCapability),
//!       )
//!       .finalize(components::lightning_component_static!(As3935Type));
//! ```

use capsules_extra::lightning::LightningSensor;
use core::mem::MaybeUninit;
use kernel::capabilities::MemoryAllocationCapability;
use kernel::component::Component;
use kernel::hil;

#[macro_export]
macro_rules! lightning_component_static {
    ($H: ty $(,)?) => {{ kernel::static_buf!(capsules_extra::lightning::LightningSensor<'static, $H>) }};
}

pub type LightningComponentType<H> = capsules_extra::lightning::LightningSensor<'static, H>;

pub struct LightningComponent<
    T: 'static + hil::sensors::LightningDriver<'static>,
    CAP: MemoryAllocationCapability + 'static,
> {
    board_kernel: &'static kernel::Kernel,
    driver_num: usize,
    sensor: &'static T,
    mem_cap: CAP,
}

impl<T: 'static + hil::sensors::LightningDriver<'static>, CAP: MemoryAllocationCapability + 'static>
    LightningComponent<T, CAP>
{
    pub fn new(
        board_kernel: &'static kernel::Kernel,
        driver_num: usize,
        sensor: &'static T,
        mem_cap: CAP,
    ) -> LightningComponent<T, CAP> {
        LightningComponent {
            board_kernel,
            driver_num,
            sensor,
            mem_cap,
        }
    }
}

impl<T: 'static + hil::sensors::LightningDriver<'static>, CAP: MemoryAllocationCapability + 'static>
    Component for LightningComponent<T, CAP>
{
    type StaticInput = &'static mut MaybeUninit<LightningSensor<'static, T>>;
    type Output = &'static LightningSensor<'static, T>;

    fn finalize(self, s: Self::StaticInput) -> Self::Output {
        let lightning = s.write(LightningSensor::new(
            self.sensor,
            self.board_kernel
                .create_grant(self.driver_num, &self.mem_cap),
        ));

        hil::sensors::LightningDriver::set_client(self.sensor, lightning);
        lightning
    }
}
