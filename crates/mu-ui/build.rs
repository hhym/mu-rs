fn main() {
    // 主界面与迷你窗在同一个 .slint 里,一次编译同时产出 MainWindow 与 MiniWindow。
    // 这么做的原因:Theme 是 global,跨编译单元会各自实例化,而且 import 过来的属性值
    // 会在编译期被折叠成常量 —— 那样切主题时迷你窗不会变色。
    slint_build::compile("ui/app.slint").expect("编译 Slint 界面失败");
}