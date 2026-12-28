//! Helper process of DDT-Next for J2534 drivers, see `ddt_j2534::host`.

fn main() {
    match ddt_j2534::host::requested() {
        Some(dll) => ddt_j2534::host::run(&dll),
        None => eprintln!("This program is started by DDT-Next, there is nothing to run by hand."),
    }
}
