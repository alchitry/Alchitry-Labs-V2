# GUI Issues

Issues with the initial pass of the Alchitry Labs GUI
  * The title bar can not be dragged to move the window
  * The title bar lacks standard minimize, maximize, and close buttons
  * The GUI lacks the Alchitry Labs theme
    * See [the Alchitry Labs code](https://github.com/alchitry/Alchitry-Labs-V2/tree/master/src/main/kotlin/com/alchitry/labs2/ui/theme) for reference
    * Pull in SVG resources to use in the GUI such as the logo and menu icons
  * Crash while ctrl+clicking on a signal
    ```
    thread 'main' (535848) panicked at /home/justin/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/gpui-pre-0.3.16/src/app/entity_map.rs:192:36:
    cannot update gpui_base::input::state::InputBaseState<gpui_base::input::kind::EditorMode> while it is already being updated
    stack backtrace:
    0: __rustc::rust_begin_unwind
    at /rustc/20ddd01716a87c0fcf06ae4752d85a4abc15bcdf/library/std/src/panicking.rs:676:5
    1: core::panicking::panic_fmt
    at /rustc/20ddd01716a87c0fcf06ae4752d85a4abc15bcdf/library/core/src/panicking.rs:80:14
    2: gpui::app::entity_map::double_lease_panic
    at /home/justin/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/gpui-pre-0.3.16/src/app/entity_map.rs:312:5
    3: <gpui::app::entity_map::EntityMap>::lease_erased::{closure#0}
    at /home/justin/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/gpui-pre-0.3.16/src/app/entity_map.rs:192:36
    4: <core::option::Option<alloc::boxed::Box<dyn core::any::Any>>>::unwrap_or_else::<<gpui::app::entity_map::EntityMap>::lease_erased::{closure#0}>
    at /home/justin/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/lib/rustlib/src/rust/library/core/src/option.rs:1067:21
    5: <gpui::app::entity_map::EntityMap>::lease_erased
    at /home/justin/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/gpui-pre-0.3.16/src/app/entity_map.rs:192:18
    ```
  * Source code highlighting should follow the Alchitry Theme
    * See [LucidStyle.kt](https://github.com/alchitry/Alchitry-Labs-V2/blob/master/src/main/kotlin/com/alchitry/labs2/ui/alchitry_text_field/styles/lucid/LucidStyle.kt)
  * Support for alternative themes should exist!
  * General layout and styling does not match current labs. See below.
![Screenshot From 2026-12-09 11-47-51.png](../../../../Pictures/Screenshots/Screenshot%20From%202026-12-09%2011-47-51.png)
    