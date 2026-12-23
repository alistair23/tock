// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2026.

//! Test that the AS3935 lightning sensor can be initialised, calibrated and
//! enabled, and then disabled again.
//!
//! This test requires an AS3935 board, such as the SparkFun Lightning
//! Detector (https://www.sparkfun.com/products/15441), connected to the broken
//! out SPI bus with its CS and INT pins connected to `AS3935_CS_PIN` and
//! `AS3935_IRQ_PIN`.

use crate::AS3935;
use crate::tests::run_kernel_op;
use core::cell::Cell;
use kernel::ErrorCode;
use kernel::debug;
use kernel::hil::sensors::{LightningClient, LightningDriver};

struct LightningTestCallback {
    error: Cell<Option<ErrorCode>>,
}

unsafe impl Sync for LightningTestCallback {}

impl LightningTestCallback {
    const fn new() -> Self {
        LightningTestCallback {
            error: Cell::new(None),
        }
    }
}

impl LightningClient for LightningTestCallback {
    fn lightning_detected(&self, distance: Result<Option<u32>, ErrorCode>) {
        match distance {
            Ok(Some(km)) => debug!("Lightning detected: storm {} km away", km),
            Ok(None) => debug!("Lightning detected: storm out of range"),
            Err(e) => self.error.set(Some(e)),
        }
    }

    fn distance_changed(&self, distance: Option<u32>) {
        match distance {
            Some(km) => debug!("Lightning distance changed: storm {} km away", km),
            None => debug!("Lightning distance changed: storm out of range"),
        }
    }
}

static CALLBACK: LightningTestCallback = LightningTestCallback::new();

#[test_case]
fn run_as3935_enable_disable() {
    debug!("check run AS3935 enable and disable... ");
    run_kernel_op(100);

    let as3935 = *AS3935.get().unwrap();

    // Make sure the device has finished its startup sequence.
    run_kernel_op(10_000);

    LightningDriver::set_client(as3935, &CALLBACK);

    // Enabling powers up the sensor and calibrates the oscillators.
    as3935.enable().unwrap();
    run_kernel_op(10_000);

    assert_eq!(CALLBACK.error.get(), None);
    // The sensor should now be listening.
    assert_eq!(as3935.enable(), Err(ErrorCode::ALREADY));

    as3935.disable().unwrap();
    run_kernel_op(10_000);

    // The sensor should now be powered down.
    assert_eq!(as3935.disable(), Err(ErrorCode::ALREADY));

    debug!("    [ok]");
    run_kernel_op(100);
}
