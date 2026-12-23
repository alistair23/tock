// Licensed under the Apache License, Version 2.0 or the MIT License.
// SPDX-License-Identifier: Apache-2.0 OR MIT
// Copyright Tock Contributors 2026.

//! Provides userspace with access to lightning sensors.
//!
//! Userspace Interface
//! -------------------
//!
//! ### `subscribe` System Call
//!
//! The `subscribe` system call supports two `subscribe_number`s:
//!
//! * `0`: a callback that is called for every lightning strike detected while
//!   the process is listening. The callback arguments are:
//!   * a status code, indicating success or the error that occurred
//!   * the estimated distance to the storm in kilometers, or `0` if the storm
//!     is out of the sensor's range
//! * `1`: a callback that is called while the process is listening when the
//!   estimated distance to the storm changes without a new strike, for
//!   example as old strikes age out of the sensor's statistics. The callback
//!   arguments are:
//!   * a status code, which is always success
//!   * the new estimated distance to the storm in kilometers, or `0` if the
//!     storm is now out of the sensor's range
//!
//! ### `command` System Call
//!
//! The `command` system call support one argument `cmd` which is used to specify the specific
//! operation, currently the following cmd's are supported:
//!
//! * `0`: check whether the driver exists
//! * `1`: start listening for lightning strikes
//! * `2`: stop listening for lightning strikes
//!
//! The possible return from the 'command' system call indicates the following:
//!
//! * `Ok(())`:    The operation has been successful.
//! * `BUSY`:      The sensor is busy initialising.
//! * `NODEVICE`:  The sensor is not working.
//! * `NOSUPPORT`: Invalid `cmd`.
//! * `NOMEM`:     Insufficient memory available.
//!
//! Usage
//! -----
//!
//! You need a device that provides the `hil::sensors::LightningDriver` trait.

use kernel::grant::{AllowRoCount, AllowRwCount, Grant, UpcallCount};
use kernel::hil;
use kernel::syscall::{CommandReturn, SyscallDriver};
use kernel::{ErrorCode, ProcessId};

/// Syscall driver number.
use capsules_core::driver;
pub const DRIVER_NUM: usize = driver::NUM::Lightning as usize;

/// Ids for subscribe upcalls.
mod upcall {
    /// A lightning strike was detected.
    pub const STRIKE: usize = 0;
    /// The estimated distance to the storm changed.
    pub const DISTANCE: usize = 1;
    /// The number of upcalls the kernel stores for this grant.
    pub const COUNT: u8 = 2;
}

#[derive(Default)]
pub struct App {
    listening: bool,
}

pub struct LightningSensor<'a, H: hil::sensors::LightningDriver<'a>> {
    driver: &'a H,
    apps: Grant<App, UpcallCount<{ upcall::COUNT }>, AllowRoCount<0>, AllowRwCount<0>>,
}

impl<'a, H: hil::sensors::LightningDriver<'a>> LightningSensor<'a, H> {
    pub fn new(
        driver: &'a H,
        grant: Grant<App, UpcallCount<{ upcall::COUNT }>, AllowRoCount<0>, AllowRwCount<0>>,
    ) -> LightningSensor<'a, H> {
        LightningSensor {
            driver,
            apps: grant,
        }
    }

    fn any_listening(&self) -> bool {
        self.apps
            .iter()
            .any(|cntr| cntr.enter(|app, _| app.listening))
    }

    fn start_listening(&self, processid: ProcessId) -> CommandReturn {
        let others_listening = self.any_listening();

        let ret = match self.driver.enable() {
            Ok(()) | Err(ErrorCode::ALREADY) => Ok(()),
            // Another process already started enabling the sensor.
            Err(ErrorCode::BUSY) if others_listening => Ok(()),
            Err(e) => Err(e),
        };

        match ret {
            Ok(()) => self
                .apps
                .enter(processid, |app, _| {
                    app.listening = true;
                    CommandReturn::success()
                })
                .unwrap_or_else(|err| CommandReturn::failure(err.into())),
            Err(e) => CommandReturn::failure(e),
        }
    }

    /// Schedule `upcall_num` for every listening process.
    fn schedule_upcall(&self, upcall_num: usize, status: Result<(), ErrorCode>, distance: usize) {
        for cntr in self.apps.iter() {
            let processid = cntr.processid();
            cntr.enter(|app, upcalls| {
                let ret = if app.listening {
                    Some(upcalls.schedule_upcall(
                        upcall_num,
                        (kernel::errorcode::into_statuscode(status), distance, 0),
                    ))
                } else {
                    None
                };
                kernel::debug!(
                    "lightning: {:?} upcall {} {:?} distance {} listening {} ret {:?}",
                    processid,
                    upcall_num,
                    status,
                    distance,
                    app.listening,
                    ret
                );
            });
        }
    }

    fn stop_listening(&self, processid: ProcessId) -> CommandReturn {
        let ret = self
            .apps
            .enter(processid, |app, _| {
                app.listening = false;
            })
            .map_err(ErrorCode::from);

        if !self.any_listening() {
            // The sensor may already be off, or busy handling an event, in
            // which case there is nothing more we can do.
            let _ = self.driver.disable();
        }

        ret.into()
    }
}

impl<'a, H: hil::sensors::LightningDriver<'a>> hil::sensors::LightningClient
    for LightningSensor<'a, H>
{
    fn lightning_detected(&self, distance: Result<Option<u32>, ErrorCode>) {
        let (status, distance) = match distance {
            Ok(distance) => (Ok(()), distance.unwrap_or(0) as usize),
            Err(e) => (Err(e), 0),
        };
        self.schedule_upcall(upcall::STRIKE, status, distance);
    }

    fn distance_changed(&self, distance: Option<u32>) {
        self.schedule_upcall(upcall::DISTANCE, Ok(()), distance.unwrap_or(0) as usize);
    }
}

impl<'a, H: hil::sensors::LightningDriver<'a>> SyscallDriver for LightningSensor<'a, H> {
    fn command(
        &self,
        command_num: usize,
        _: usize,
        _: usize,
        processid: ProcessId,
    ) -> CommandReturn {
        match command_num {
            // driver existence check
            0 => CommandReturn::success(),

            // start listening for lightning
            1 => self.start_listening(processid),

            // stop listening for lightning
            2 => self.stop_listening(processid),

            _ => CommandReturn::failure(ErrorCode::NOSUPPORT),
        }
    }

    fn allocate_grant(&self, processid: ProcessId) -> Result<(), kernel::process::Error> {
        self.apps.enter(processid, |_, _| {})
    }
}
