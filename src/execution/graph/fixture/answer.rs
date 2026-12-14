#![no_std]
#[no_mangle]
pub extern "C" fn kiri_graph_value() -> u32 { left::VALUE + right::VALUE }
