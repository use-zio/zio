//! 构建脚本：只在 rlib 测试/嵌入形态（链接 libpython）下生效。
//!
//! macOS 的 Python3.framework 动态库 install name 是
//! `@rpath/Python3.framework/...`，`cargo test`（auto-initialize 起
//! 解释器）产出的测试二进制需要一条指向 framework 前缀的
//! LC_RPATH 才能加载它——pyo3 自己 build.rs 里的 rpath 只作用于
//! pyo3 这个包，不落到下游测试二进制上，所以嵌入方要自己调用
//! [`pyo3_build_config::add_python_framework_link_args`]（pyo3 指南
//! "embedding Python in Rust" 的既定做法）。
//!
//! extension-module（maturin 扩展形态）不链接 libpython，两个调用
//! 都是 no-op，不影响 Python 进程加载扩展。

fn main() {
    // framework 形态（macOS）：rpath 指向 Python3.framework 的前缀目录。
    pyo3_build_config::add_python_framework_link_args();
    // 普通 dylib 形态（Windows/Linux 及非 framework 安装）：rpath 指向
    // libpython 所在的 lib 目录。
    pyo3_build_config::add_libpython_rpath_link_args();
}
