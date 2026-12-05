//! Raw NHSPICE ABI v1 declarations. See the native header for lifetimes and invariants.
#![deny(unsafe_op_in_unsafe_fn)]

use std::ffi::{c_char, c_void};

pub const ABI_V1: u32 = 0x0001_0000;
pub const MODEL_XSPICE: u32 = 1;
pub const MODEL_CIDER: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Sample {
    pub seconds: f64,
    pub volts: f64,
}

pub type Cancel = unsafe extern "C" fn(*mut c_void) -> i32;

pub type Point = unsafe extern "C" fn(f64, f64, f64, *mut c_void) -> i32;

#[repr(C)]
pub struct Channel {
    pub kind: u32,
    pub name_size: u32,
    pub name: *const c_char,
}

#[repr(C)]
pub struct Value {
    pub real: f64,
    pub imag: f64,
}

pub type Row = unsafe extern "C" fn(f64, *const Value, u32, *mut c_void) -> i32;

#[repr(C)]
pub struct Model {
    pub name: *const c_char,
    pub name_size: u32,
    pub pin_count: u32,
    pub source: *const c_char,
    pub source_size: u32,
}

#[repr(C)]
pub struct EventChannel {
    pub name: *const c_char,
    pub name_size: u32,
}

pub type Event = unsafe extern "C" fn(f64, u32, u32, u32, *mut c_void) -> i32;

#[repr(C)]
pub struct ModelJob {
    pub deck: *const c_char,
    pub deck_size: u32,
    pub channels: *const Channel,
    pub channel_count: u32,
    pub analysis: u32,
    pub source: *const c_char,
    pub source_size: u32,
    pub start: f64,
    pub stop: f64,
    pub step: f64,
    pub ac_points: u32,
    pub capacity: u32,
    pub models: *const Model,
    pub model_count: u32,
    pub digital_module: *const c_char,
    pub events: *const EventChannel,
    pub event_channels: u32,
    pub event_capacity: u32,
    pub row: Option<Row>,
    pub event: Option<Event>,
    pub cancel: Option<Cancel>,
    pub user: *mut c_void,
}

unsafe extern "C" {
    pub fn nhspice_run_stream_v1(
        deck: *const c_char,
        deck_bytes: u32,
        node: *const c_char,
        node_bytes: u32,
        analysis: u32,
        step: f64,
        stop: f64,
        capacity: u32,
        count: *mut u32,
        point: Option<Point>,
        cancel: Option<Cancel>,
        user: *mut c_void,
        diagnostic: *mut c_char,
        diagnostic_capacity: u32,
    ) -> i32;

    pub fn nhspice_run_sweep_v1(
        deck: *const c_char,
        deck_bytes: u32,
        node: *const c_char,
        node_bytes: u32,
        analysis: u32,
        source: *const c_char,
        source_bytes: u32,
        start: f64,
        stop: f64,
        step: f64,
        ac_points: u32,
        capacity: u32,
        count: *mut u32,
        point: Option<Point>,
        cancel: Option<Cancel>,
        user: *mut c_void,
        diagnostic: *mut c_char,
        diagnostic_capacity: u32,
    ) -> i32;

    pub fn nhspice_run_channels_v1(
        deck: *const c_char,
        deck_bytes: u32,
        channels: *const Channel,
        channel_count: u32,
        analysis: u32,
        source: *const c_char,
        source_bytes: u32,
        start: f64,
        stop: f64,
        step: f64,
        ac_points: u32,
        capacity: u32,
        count: *mut u32,
        row: Option<Row>,
        cancel: Option<Cancel>,
        user: *mut c_void,
        diagnostic: *mut c_char,
        diagnostic_capacity: u32,
    ) -> i32;

    pub fn nhspice_run_models_v1(
        job: *const ModelJob,
        row_count: *mut u32,
        event_count: *mut u32,
        diagnostic: *mut c_char,
        diagnostic_capacity: u32,
    ) -> i32;

    pub fn nhspice_abi_version() -> u32;
    pub fn nhspice_model_features_v1() -> u32;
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
