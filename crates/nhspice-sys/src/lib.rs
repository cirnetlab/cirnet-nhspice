//! Raw NHSPICE ABI v1 declarations. See the native header for lifetimes and invariants.
#![deny(unsafe_op_in_unsafe_fn)]

use std::ffi::{c_char, c_void};

pub const ABI_V1: u32 = 0x0001_0000;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Sample {
    pub seconds: f64,
    pub volts: f64,
}

pub type Cancel = unsafe extern "C" fn(*mut c_void) -> i32;

unsafe extern "C" {
    pub fn nhspice_abi_version() -> u32;
    pub fn nhspice_limit_worker_v1() -> i32;
    pub fn nhspice_run_v1(
        deck: *const c_char,
        deck_bytes: u32,
        node: *const c_char,
        node_bytes: u32,
        analysis: u32,
        step: f64,
        stop: f64,
        samples: *mut Sample,
        capacity: u32,
        count: *mut u32,
        cancel: Option<Cancel>,
        user: *mut c_void,
        diagnostic: *mut c_char,
        diagnostic_capacity: u32,
    ) -> i32;
}
