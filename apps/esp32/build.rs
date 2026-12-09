//! Build script for the Zio ESP32-C3 firmware.
//!
//! `esp-idf-sys` publishes the ESP-IDF build's cfg flags, include paths and
//! link arguments through Cargo metadata (`DEP_ESP_IDF_*`). `embuild`
//! reads that metadata back and re-emits it as `cargo:rustc-cfg`,
//! `cargo:rustc-link-search` and `cargo:rustc-link-lib` lines for THIS
//! crate — without it the firmware crate would be compiled without the
//! IDF's `__idf__` cfg and would fail to link against the IDF runtime.
//!
//! The `espidf` feature of `embuild` must be enabled for
//! `embuild::espidf::sysenv` to exist; it is declared in `Cargo.toml`.

fn main() {
    embuild::espidf::sysenv::output();
}
