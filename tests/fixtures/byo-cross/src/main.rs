extern "C" {
    fn answer() -> i32;
}

fn main() {
    // The target archive defines this function with the C ABI and no arguments.
    println!("answer={}", unsafe { answer() });
}
