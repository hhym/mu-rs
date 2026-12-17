fn main() {
    // 主界面与迷你窗在同一个 .slint 里,一次编译同时产出 MainWindow 与 MiniWindow。
    // 这么做的原因:Theme 是 global,跨编译单元会各自实例化,而且 import 过来的属性值
    // 会在编译期被折叠成常量 —— 那样切主题时迷你窗不会变色。
    slint_build::compile("ui/app.slint").expect("编译 Slint 界面失败");

    // 运行时窗口图标(<窗口>.icon)只管任务栏/Alt-Tab;资源管理器里看到的 exe 图标
    // 是资源段里的 RT_GROUP_ICON,必须在链接期塞进去。只在 Windows 宿主上做,
    // Linux 构建不碰 winres。
    #[cfg(windows)]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("ui/icons/mu.ico");
        res.set("ProductName", "μ (Mu)");
        res.set("FileDescription", "μ (Mu) 音乐管理器");
        res.set("LegalCopyright", "GPL-2.0");
        res.compile().expect("写入 Windows 图标资源失败");
    }
    println!("cargo:rerun-if-changed=ui/icons/mu.ico");
}