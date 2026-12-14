#![no_std]
mod value;

#[no_mangle]
pub extern "C" fn kiri_fixture_value() -> u32 {
    value::ANSWER
}
