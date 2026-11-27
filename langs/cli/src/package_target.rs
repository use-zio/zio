//! 静态 target / IO profile 合同（P04/B05 最小切片）。
//!
//! 定位：ADR-056（复位计划 §5.4/§5.6 已冻结项）运行时层 IOProfile 的
//! *静态最小形状*——给定 target 声明的 io profile 与 capability 需求，
//! 纯数据回答两件事：
//!
//! 1. 该 profile 允许哪些 IO 操作（[`IOProfile::io_surface`] / `allows`）；
//! 2. capability 需求能否在该 profile 上成立（[`TargetDeclaration::check`]），
//!    成立时映射为 harness `CapabilitySet` 的需求位。
//!
//! 边界：本模块不执行任何 IO、不改 reader/VM/ABI、不授予任何能力。
//! `CapabilitySet` 在这里只作*需求声明*（ADR-046：声明不是授权），
//! 运行期授权仍由启动器决定（ADR-011）。清单字段的喂入由
//! `package_manifest.rs` 接线，CLI 面由 `main.rs` 接线（本切片之外）；
//! 诊断是纯消息字符串，span 前缀（如 `package.zio:2:4: `）由接线层组装。
//!
//! 词表依据：复位计划 §5.4/§5.6 示例已明确的词——io profile 名
//! `host` / `browser` / `firmware`，target 名 `script` / `web` /
//! `firmware`，capability 名 `filesystem` / `process`，feature 名
//! `dom` / `fetch` / `no-threads` / `no-dynamic-eval`。feature 名本切片
//! 只透传不校验（feature 字典治理是 ADR-056 草案开放项）。
//!
//! 命名：IO 前缀全大写是复位计划冻结决策 ⑦（IOHost、IOProfile、…，
//! clippy acronym allow）。既有 `IoHost` 的统一改名是迁移挂账，本切片
//! 不改既有文件，诊断引用 IoHost 方法名时沿用其现名。

use zio_core::harness::{Capability, CapabilitySet};

/// 一个静态 IO 操作位：`IoHost` 方法表（`langs/core/src/io.rs`）中可在
/// profile 合同里单独允许或拒绝的一项。名字与方法一一对应。
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum IoOp {
    Print,
    Println,
    ReadLine,
    CurrentDir,
    ReadFile,
    WriteFile,
    FileExists,
    CanonicalizePath,
    IsDirectory,
    ReadFileBytes,
    WriteFileBytes,
    ReadResource,
    ListResources,
}

impl IoOp {
    /// IoHost 方法名（诊断引用静态合同面用）。
    pub fn host_method(self) -> &'static str {
        match self {
            Self::Print => "print",
            Self::Println => "println",
            Self::ReadLine => "read_line",
            Self::CurrentDir => "current_dir",
            Self::ReadFile => "read_file",
            Self::WriteFile => "write_file",
            Self::FileExists => "file_exists",
            Self::CanonicalizePath => "canonicalize_path",
            Self::IsDirectory => "is_directory",
            Self::ReadFileBytes => "read_file_bytes",
            Self::WriteFileBytes => "write_file_bytes",
            Self::ReadResource => "read_resource",
            Self::ListResources => "list_resources",
        }
    }
}

impl std::fmt::Display for IoOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.host_method())
    }
}

/// 运行时层 IOProfile 的静态最小形状（ADR-056：target 选定）。内置三
/// profile 与复位计划 §5.4/§5.6 示例一一对应：`(io host)` ↔ script、
/// `(io browser)` ↔ web、`(io firmware)` ↔ firmware。
///
/// 冻结决策 ⑦ 要求 IO 前缀全大写；`IO` 在类型名里属非驼峰，按
/// `nonstandard_style` 组放行——具体 lint 名（upper_case_acronyms）随
/// 工具链代际变动，组名两代一致。
#[allow(nonstandard_style)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum IOProfile {
    /// 宿主进程形态（CLI / launcher 直接运行）：完整本地 IO 面。
    Script,
    /// 浏览器形态：无写面、无子进程、无工作目录、无 stdin；读经虚拟
    /// 文件 / 资源面（BrowserIoHost 现状）。
    Web,
    /// 嵌入式形态：只读文件面、无 stdin、无目录语义、无子进程。
    Firmware,
}

impl IOProfile {
    /// 清单 `(io NAME)` 字段解析：只认完整单词 host / browser / firmware
    /// （ADR-056 词表：只用完整单词；target 名不作 io 名）。
    pub fn parse(io_field: &str) -> Result<Self, String> {
        match io_field {
            "host" => Ok(Self::Script),
            "browser" => Ok(Self::Web),
            "firmware" => Ok(Self::Firmware),
            other => Err(format!(
                "unknown io profile `{other}` (expected host / browser / firmware)"
            )),
        }
    }

    /// 清单 `(target NAME ...)` 的 target 名到 profile。
    pub fn from_target(target: &str) -> Result<Self, String> {
        match target {
            "script" => Ok(Self::Script),
            "web" => Ok(Self::Web),
            "firmware" => Ok(Self::Firmware),
            other => Err(format!(
                "unknown target `{other}` (expected script / web / firmware)"
            )),
        }
    }

    /// target 名与 io 字段是否指向同一 profile（清单一致性检查用）。
    pub fn matches_target(self, target: &str) -> bool {
        Self::from_target(target) == Ok(self)
    }

    /// io 字段名（诊断里回显 profile 用）。
    pub fn io_name(self) -> &'static str {
        match self {
            Self::Script => "host",
            Self::Web => "browser",
            Self::Firmware => "firmware",
        }
    }

    /// 该 profile 允许的完整静态 IO 面。三个面互为精确集合：
    ///
    /// - script（11）：本地宿主全操作面；`read_resource` /
    ///   `list_resources` 走 IoHost 缺省的类型化拒绝，不入面。
    /// - web（9）：读与资源在、写 / 工作目录 / stdin 不在。
    /// - firmware（8）：在 web 基础上再去掉 stdin（嵌入式无控制台输入）。
    pub fn io_surface(self) -> &'static [IoOp] {
        const SCRIPT: &[IoOp] = &[
            IoOp::Print,
            IoOp::Println,
            IoOp::ReadLine,
            IoOp::CurrentDir,
            IoOp::ReadFile,
            IoOp::WriteFile,
            IoOp::FileExists,
            IoOp::CanonicalizePath,
            IoOp::IsDirectory,
            IoOp::ReadFileBytes,
            IoOp::WriteFileBytes,
        ];
        const WEB: &[IoOp] = &[
            IoOp::Print,
            IoOp::Println,
            IoOp::ReadFile,
            IoOp::FileExists,
            IoOp::CanonicalizePath,
            IoOp::IsDirectory,
            IoOp::ReadFileBytes,
            IoOp::ReadResource,
            IoOp::ListResources,
        ];
        const FIRMWARE: &[IoOp] = &[
            IoOp::Print,
            IoOp::Println,
            IoOp::ReadFile,
            IoOp::FileExists,
            IoOp::CanonicalizePath,
            IoOp::ReadFileBytes,
            IoOp::ReadResource,
            IoOp::ListResources,
        ];
        match self {
            Self::Script => SCRIPT,
            Self::Web => WEB,
            Self::Firmware => FIRMWARE,
        }
    }

    /// 该 profile 是否允许此 IO 操作。
    pub fn allows(self, op: IoOp) -> bool {
        self.io_surface().contains(&op)
    }

    /// [`IOProfile::allows`] 的反面，拒绝合同断言用。
    #[cfg(test)]
    pub fn rejects(self, op: IoOp) -> bool {
        !self.allows(op)
    }

    /// profile 静态 IO 面成立所需的*装配最小*能力位（需求声明，非授予）：
    /// script 的面含文件读写（运行期由启动器 grants 收窄），web 的面全部
    /// 落在浏览器内（无需本地位），firmware 的面是只读文件。进程 / 网络
    /// 位不在此列——只经 capability 声明引入（[`Self::map_capability`]）。
    pub fn base_capabilities(self) -> CapabilitySet {
        if self == Self::Web {
            return CapabilitySet::empty(); // Browser virtual reads are not host filesystem grants.
        }
        CapabilitySet::from_bits(
            [
                (IoOp::ReadFile, Capability::FileRead),
                (IoOp::WriteFile, Capability::FileWrite),
            ]
            .into_iter()
            .filter_map(|(op, capability)| self.allows(op).then_some(capability)),
        )
    }

    /// capability 声明在该 profile 上的映射。`Err` = 声明在该 profile 上
    /// 静态不成立（capability 拒绝合同）。
    pub fn map_capability(self, cap: CapabilityName) -> Result<CapabilitySet, String> {
        match (self, cap) {
            (Self::Script, CapabilityName::Filesystem) => Ok(CapabilitySet::from_bits([
                Capability::FileRead,
                Capability::FileWrite,
            ])),
            (Self::Script, CapabilityName::Process) => {
                Ok(CapabilitySet::with(Capability::ProcessSpawn))
            }
            (Self::Script, CapabilityName::Network) => Ok(CapabilitySet::with(Capability::Network)),
            (Self::Web, CapabilityName::Filesystem) => Err(
                "capability `filesystem` does not hold on browser targets: no writable \
                 filesystem; file reads need no capability"
                    .into(),
            ),
            (Self::Web, CapabilityName::Process) => Err(
                "capability `process` does not hold on browser targets: no child \
                 processes in a browser profile"
                    .into(),
            ),
            (Self::Web, CapabilityName::Network) => Err(
                "network on browser targets goes through the `fetch` feature, not a \
                 capability — declare (feature fetch)"
                    .into(),
            ),
            (Self::Firmware, CapabilityName::Filesystem) => {
                // 嵌入式文件面是只读的（flash / 资源镜像），映射收窄为 FileRead。
                Ok(CapabilitySet::with(Capability::FileRead))
            }
            (Self::Firmware, CapabilityName::Process) => Err(
                "capability `process` does not hold on firmware targets: embedded \
                 profiles have no child processes"
                    .into(),
            ),
            (Self::Firmware, CapabilityName::Network) => {
                Err("capability `network` does not hold on firmware targets".into())
            }
        }
    }
}

/// 清单 `(capability NAME)` 的已冻结词表项。`dom` / `fetch` 是 feature
/// 不是 capability：解析即拒绝并给出正确声明形式。
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum CapabilityName {
    Filesystem,
    Process,
    Network,
}

impl CapabilityName {
    pub fn parse(name: &str) -> Result<Self, String> {
        match name {
            "filesystem" => Ok(Self::Filesystem),
            "process" => Ok(Self::Process),
            "network" => Ok(Self::Network),
            "dom" | "fetch" => Err(format!(
                "`{name}` is a feature, not a capability — declare it as (feature {name})"
            )),
            other => Err(format!(
                "unknown capability `{other}` (expected filesystem / process / network)"
            )),
        }
    }
}

/// 一条 `(target NAME ...)` 声明的静态形状：target 名、io profile 与
/// feature / capability 名单。字段由 `package_manifest.rs` 解析清单时
/// 喂入；本模块只做静态检查。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetDeclaration {
    pub target_name: String,
    pub profile: IOProfile,
    pub features: Vec<String>,
    pub capabilities: Vec<CapabilityName>,
}

impl TargetDeclaration {
    pub fn new(target_name: &str, profile: IOProfile) -> Self {
        Self {
            target_name: target_name.to_string(),
            profile,
            features: Vec::new(),
            capabilities: Vec::new(),
        }
    }

    /// 追加一个 feature 名。feature 字典治理是开放决策（ADR-056 草案
    /// 开放项），本切片透传不校验。
    pub fn with_feature(mut self, name: impl Into<String>) -> Self {
        self.features.push(name.into());
        self
    }

    /// 追加一个 capability 需求（已解析为词表项）。
    pub fn with_capability(mut self, cap: CapabilityName) -> Self {
        self.capabilities.push(cap);
        self
    }

    /// 静态检查：target 名 ↔ io profile 一致性 + 逐项 capability 拒绝
    /// 合同。`Ok` = 检查通过，`required` 是装配最小位与声明映射位的
    /// 并集（需求声明，非授予）；`Err` = 全部诊断消息。
    pub fn check(&self) -> Result<TargetCheck, Vec<String>> {
        let mut diags = Vec::new();
        if !self.profile.matches_target(&self.target_name) {
            diags.push(format!(
                "target `{}` does not match io profile `{}`",
                self.target_name,
                self.profile.io_name(),
            ));
        }
        let mut required = self.profile.base_capabilities();
        for cap in &self.capabilities {
            match self.profile.map_capability(*cap) {
                Ok(bits) => required = required.union(&bits),
                Err(msg) => diags.push(msg),
            }
        }
        if diags.is_empty() {
            Ok(TargetCheck { required })
        } else {
            Err(diags)
        }
    }
}

/// 检查通过的产物：累计能力需求位。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetCheck {
    pub required: CapabilitySet,
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_OPS: [IoOp; 13] = [
        IoOp::Print,
        IoOp::Println,
        IoOp::ReadLine,
        IoOp::CurrentDir,
        IoOp::ReadFile,
        IoOp::WriteFile,
        IoOp::FileExists,
        IoOp::CanonicalizePath,
        IoOp::IsDirectory,
        IoOp::ReadFileBytes,
        IoOp::WriteFileBytes,
        IoOp::ReadResource,
        IoOp::ListResources,
    ];

    // ── profile 描述合同 ──

    #[test]
    fn io_field_parses_only_the_three_frozen_profile_words() {
        assert_eq!(IOProfile::parse("host"), Ok(IOProfile::Script));
        assert_eq!(IOProfile::parse("browser"), Ok(IOProfile::Web));
        assert_eq!(IOProfile::parse("firmware"), Ok(IOProfile::Firmware));
        // target 名不作 io 名：io 字段只认 host / browser / firmware。
        assert!(IOProfile::parse("script").is_err());
        assert!(IOProfile::parse("web").is_err());
        let e = IOProfile::parse("gpu").unwrap_err();
        assert!(e.contains("unknown io profile `gpu`"), "{e}");
        assert!(e.contains("host / browser / firmware"), "{e}");
    }

    #[test]
    fn target_names_map_to_profiles() {
        assert_eq!(IOProfile::from_target("script"), Ok(IOProfile::Script));
        assert_eq!(IOProfile::from_target("web"), Ok(IOProfile::Web));
        assert_eq!(IOProfile::from_target("firmware"), Ok(IOProfile::Firmware));
        assert!(IOProfile::from_target("webapp").is_err());
        // host 是 io 名，不是 target 名。
        assert!(IOProfile::from_target("host").is_err());
    }

    #[test]
    fn script_profile_surface_is_the_full_local_io_face() {
        let surface = IOProfile::Script.io_surface();
        assert_eq!(surface.len(), 11);
        for op in [
            IoOp::Print,
            IoOp::Println,
            IoOp::ReadLine,
            IoOp::CurrentDir,
            IoOp::ReadFile,
            IoOp::WriteFile,
            IoOp::FileExists,
            IoOp::CanonicalizePath,
            IoOp::IsDirectory,
            IoOp::ReadFileBytes,
            IoOp::WriteFileBytes,
        ] {
            assert!(surface.contains(&op), "script must allow {op:?}");
        }
        // 资源面走宿主缺省拒绝（IoHost 类型化拒绝），不入静态面。
        assert!(IOProfile::Script.rejects(IoOp::ReadResource));
        assert!(IOProfile::Script.rejects(IoOp::ListResources));
    }

    #[test]
    fn web_profile_surface_has_no_write_no_cwd_no_stdin() {
        let surface = IOProfile::Web.io_surface();
        assert_eq!(surface.len(), 9);
        assert!(IOProfile::Web.rejects(IoOp::WriteFile));
        assert!(IOProfile::Web.rejects(IoOp::WriteFileBytes));
        assert!(IOProfile::Web.rejects(IoOp::CurrentDir));
        assert!(IOProfile::Web.rejects(IoOp::ReadLine));
        for op in [
            IoOp::Print,
            IoOp::Println,
            IoOp::ReadFile,
            IoOp::FileExists,
            IoOp::CanonicalizePath,
            IoOp::IsDirectory,
            IoOp::ReadFileBytes,
            IoOp::ReadResource,
            IoOp::ListResources,
        ] {
            assert!(surface.contains(&op), "web must allow {op:?}");
        }
    }

    #[test]
    fn firmware_profile_surface_is_read_only_without_stdin() {
        let surface = IOProfile::Firmware.io_surface();
        assert_eq!(surface.len(), 8);
        assert!(IOProfile::Firmware.rejects(IoOp::WriteFile));
        assert!(IOProfile::Firmware.rejects(IoOp::WriteFileBytes));
        assert!(IOProfile::Firmware.rejects(IoOp::ReadLine));
        assert!(IOProfile::Firmware.rejects(IoOp::CurrentDir));
        assert!(IOProfile::Firmware.rejects(IoOp::IsDirectory));
        assert!(IOProfile::Firmware.allows(IoOp::ReadFile));
        assert!(IOProfile::Firmware.allows(IoOp::ReadResource));
    }

    #[test]
    fn rejection_matrix_covers_every_profile_and_op_without_holes() {
        // 全矩阵性质：13 op × 3 profile 每格恰好一个布尔，allows 与
        // rejects 互补且与 io_surface 一致——拒绝合同无洞。
        for profile in [IOProfile::Script, IOProfile::Web, IOProfile::Firmware] {
            for op in ALL_OPS {
                assert_eq!(
                    profile.allows(op),
                    profile.io_surface().contains(&op),
                    "{profile:?} × {op:?}"
                );
                assert_ne!(
                    profile.allows(op),
                    profile.rejects(op),
                    "{profile:?} × {op:?}"
                );
            }
        }
    }

    // ── capability 映射与拒绝合同 ──

    #[test]
    fn filesystem_maps_per_profile() {
        let fs = CapabilityName::parse("filesystem").unwrap();
        let script = IOProfile::Script.map_capability(fs).unwrap();
        assert!(script.contains(Capability::FileRead));
        assert!(script.contains(Capability::FileWrite));
        assert!(!script.contains(Capability::ProcessSpawn));
        let firmware = IOProfile::Firmware.map_capability(fs).unwrap();
        assert!(firmware.contains(Capability::FileRead));
        assert!(!firmware.contains(Capability::FileWrite));
        let e = IOProfile::Web.map_capability(fs).unwrap_err();
        assert!(e.contains("filesystem"), "{e}");
        assert!(e.contains("browser"), "{e}");
    }

    #[test]
    fn process_maps_only_on_script() {
        let p = CapabilityName::parse("process").unwrap();
        let script = IOProfile::Script.map_capability(p).unwrap();
        assert!(script.contains(Capability::ProcessSpawn));
        assert!(!script.contains(Capability::FileRead));
        for (profile, label) in [
            (IOProfile::Web, "browser"),
            (IOProfile::Firmware, "firmware"),
        ] {
            let e = profile.map_capability(p).unwrap_err();
            assert!(e.contains("process"), "{label}: {e}");
        }
    }

    #[test]
    fn network_on_web_points_at_the_fetch_feature() {
        let n = CapabilityName::parse("network").unwrap();
        assert!(
            IOProfile::Script
                .map_capability(n)
                .unwrap()
                .contains(Capability::Network)
        );
        let e = IOProfile::Web.map_capability(n).unwrap_err();
        assert!(e.contains("feature fetch"), "{e}");
        assert!(IOProfile::Firmware.map_capability(n).is_err());
    }

    #[test]
    fn dom_and_fetch_are_features_not_capabilities() {
        for name in ["dom", "fetch"] {
            let e = CapabilityName::parse(name).unwrap_err();
            assert!(e.contains("feature"), "{name}: {e}");
            assert!(e.contains(&format!("(feature {name})")), "{name}: {e}");
        }
    }

    #[test]
    fn unknown_capability_names_are_rejected_with_the_word_list() {
        let e = CapabilityName::parse("root").unwrap_err();
        assert!(e.contains("unknown capability `root`"), "{e}");
        assert!(e.contains("filesystem / process / network"), "{e}");
    }

    // ── TargetDeclaration::check 拒绝合同 ──

    #[test]
    fn script_declaration_with_the_frozen_example_shape_passes() {
        // 复位计划 §5.4：(target script ... (capability filesystem)
        // (capability process))
        let declaration = TargetDeclaration::new("script", IOProfile::Script)
            .with_capability(CapabilityName::Filesystem)
            .with_capability(CapabilityName::Process);
        let ok = declaration.check().unwrap();
        assert!(ok.required.contains(Capability::FileRead));
        assert!(ok.required.contains(Capability::FileWrite));
        assert!(ok.required.contains(Capability::ProcessSpawn));
        assert!(!ok.required.contains(Capability::Network));
        assert!(!ok.required.contains(Capability::JsEngine));
    }

    #[test]
    fn web_declaration_rejects_filesystem_and_process_together() {
        let declaration = TargetDeclaration::new("web", IOProfile::Web)
            .with_capability(CapabilityName::Filesystem)
            .with_capability(CapabilityName::Process);
        let diags = declaration.check().unwrap_err();
        assert_eq!(diags.len(), 2, "{diags:?}");
        assert!(diags.iter().all(|m| m.contains("browser")), "{diags:?}");
    }

    #[test]
    fn target_name_and_io_field_must_agree() {
        let declaration = TargetDeclaration::new("web", IOProfile::Script);
        let diags = declaration.check().unwrap_err();
        assert!(diags[0].contains("does not match io profile"), "{diags:?}");
        assert!(
            TargetDeclaration::new("web", IOProfile::Web)
                .check()
                .is_ok()
        );
    }

    #[test]
    fn firmware_filesystem_maps_to_read_only() {
        let declaration = TargetDeclaration::new("firmware", IOProfile::Firmware)
            .with_capability(CapabilityName::Filesystem);
        let ok = declaration.check().unwrap();
        assert!(ok.required.contains(Capability::FileRead));
        assert!(!ok.required.contains(Capability::FileWrite));
        assert!(!ok.required.contains(Capability::ProcessSpawn));
    }

    #[test]
    fn features_pass_through_untouched_for_now() {
        // feature 字典治理是开放决策（ADR-056 草案开放项）；本切片不校验。
        let declaration = TargetDeclaration::new("web", IOProfile::Web)
            .with_feature("dom")
            .with_feature("fetch");
        assert!(declaration.check().is_ok());
        assert_eq!(
            declaration.features,
            vec!["dom".to_string(), "fetch".to_string()]
        );
    }

    #[test]
    fn required_capabilities_are_demands_not_grants() {
        // 需求位不等于授予（ADR-046）：web 无声明时需求为空集。
        let ok = TargetDeclaration::new("web", IOProfile::Web)
            .check()
            .unwrap();
        assert!(ok.required.is_empty());
    }
}
