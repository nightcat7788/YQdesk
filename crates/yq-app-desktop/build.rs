fn main() {
    slint_build::compile("ui/main_window.slint").unwrap();
    slint_build::compile("ui/stream_window.slint").unwrap();
    slint_build::compile("ui/file_window.slint").unwrap();
}
