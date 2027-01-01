#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

fn main() {
    if let Err(error) = biliskiff::desktop::show() {
        rfd::MessageDialog::new()
            .set_title("BiliSkiff")
            .set_description(format!("无法启动图形界面。{error}"))
            .set_level(rfd::MessageLevel::Error)
            .show();
    }
}
