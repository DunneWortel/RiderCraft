//! Gives the Windows program its icon and name. gpui takes the icon with number 1 for its windows.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/app-icon/ridercraft.ico");
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon_with_id("assets/app-icon/ridercraft.ico", "1")
        .set("FileDescription", "RiderCraft")
        .set("ProductName", "RiderCraft")
        .compile()
        .expect("the icon goes into the program");
}
