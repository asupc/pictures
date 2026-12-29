fn main() {
    // 仅在 Windows 上嵌入图标与版本资源；图标文件为项目根目录已有的 Pictures.ico
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("Pictures.ico");
        res.set("ProductName", "Pictures");
        res.set("FileDescription", "Pictures 图片阅读器");
        res.set("FileVersion", "1.0.0.0");
        res.set("ProductVersion", "1.0.0.0");
        if let Err(e) = res.compile() {
            println!("cargo:warning=嵌入资源失败: {e}");
        }
    }
    println!("cargo:rerun-if-changed=Pictures.ico");
    println!("cargo:rerun-if-changed=build.rs");
}
