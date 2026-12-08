//! ADR-087 D4/D5 unit contracts for the package resolution graph: the
//! identity tuple keys the cache, only declared dependency edges
//! authorize a pack, package-relative paths cannot escape the package
//! root, `self/…` anchors the package root, and a scope with no package
//! root never gets one guessed. Every case runs the real graph against
//! real files through the standard IoHost.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use zio_core::io::StdIoHost;
use zio_core::module::{
    PackageGraph, PackageNode, Resolution, V1RequireShape, classify_v1_require_shape,
    split_require_major,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_root(tag: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "zio-module-graph-{tag}-{}-{}",
        std::process::id(),
        id
    ));
    std::fs::create_dir_all(&root).expect("create temp root");
    root
}

fn write_file(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
    std::fs::write(path, content).expect("write file");
}

fn pack(key: &str, package: &str, major: u64, sha: &str, root: PathBuf) -> (String, PackageNode) {
    (
        key.to_string(),
        PackageNode {
            key: key.to_string(),
            package: package.to_string(),
            major,
            sha256: sha.to_string(),
            root,
            deps: std::collections::BTreeMap::new(),
        },
    )
}

const IO: StdIoHost = StdIoHost;

fn graph_of(
    packs: Vec<(String, PackageNode)>,
    roots: &[(&str, &str)],
    project: Option<&Path>,
) -> PackageGraph {
    PackageGraph {
        packs: packs.into_iter().collect(),
        foreign: Vec::new(),
        roots: roots
            .iter()
            .map(|(alias, key)| (alias.to_string(), key.to_string()))
            .collect(),
        project_root: project.map(Path::to_path_buf),
    }
}

type Resolved = (PathBuf, String, String, u64, Vec<String>);

fn expect_graph(resolution: Result<Resolution, zio_core::error::EvalError>) -> Resolved {
    match resolution.expect("resolution succeeds") {
        Resolution::Graph(resolved) => (
            resolved.file,
            resolved.identity.package,
            resolved.identity.sha256,
            resolved.identity.major,
            resolved.display,
        ),
        Resolution::Plain(_) => panic!("expected a graph resolution"),
    }
}

fn expect_plain(resolution: Result<Resolution, zio_core::error::EvalError>) {
    match resolution.expect("resolution succeeds") {
        Resolution::Plain(_) => {}
        Resolution::Graph(_) => panic!("expected a plain (legacy) resolution"),
    }
}

fn error_text(resolution: Result<Resolution, zio_core::error::EvalError>) -> String {
    format!("{}", resolution.expect_err("resolution must fail"))
}

#[test]
fn classify_and_major_split() {
    assert_eq!(
        classify_v1_require_shape("./util").unwrap(),
        V1RequireShape::Relative
    );
    assert_eq!(
        classify_v1_require_shape("../common/x").unwrap(),
        V1RequireShape::Relative
    );
    assert_eq!(
        classify_v1_require_shape("self/config").unwrap(),
        V1RequireShape::SelfAnchor
    );
    assert_eq!(
        classify_v1_require_shape("vendor/http/client@2").unwrap(),
        V1RequireShape::Package
    );
    assert!(classify_v1_require_shape("a//b").is_err());
    assert!(classify_v1_require_shape("a/b/").is_err());

    let (base, major) = split_require_major("vendor/http/client@2").unwrap();
    assert_eq!(base, "vendor/http/client");
    assert_eq!(major, Some(2));
    let (base, major) = split_require_major("vendor/http/client").unwrap();
    assert_eq!(base, "vendor/http/client");
    assert_eq!(major, None);
    // A non-numeric @ is part of the name, not a version.
    let (base, major) = split_require_major("pkg/name@x").unwrap();
    assert_eq!(base, "pkg/name@x");
    assert_eq!(major, None);
    assert!(split_require_major("pkg/@3").is_err());
}

#[test]
fn declared_edge_resolves_pack_and_identity() {
    let root = tmp_root("edge");
    let pack_v2 = root.join("packs/vendor/http/2.0.0");
    let pack_v1 = root.join("packs/vendor/http/1.0.0");
    write_file(&pack_v2.join("vendor/http/client.zio"), "(def two 2)\n");
    write_file(&pack_v1.join("vendor/http/client.zio"), "(def one 1)\n");
    let graph = graph_of(
        vec![
            pack("vendor/http@2", "vendor/http", 2, "sha-2", pack_v2.clone()),
            pack("vendor/http@1", "vendor/http", 1, "sha-1", pack_v1.clone()),
        ],
        &[("http", "vendor/http@2"), ("old", "vendor/http@1")],
        None,
    );

    // Both majors declared: the unversioned spelling is ambiguous and
    // the explicit major is required.
    let error = error_text(graph.resolve("vendor/http/client", None, false, &IO));
    assert!(error.contains("majors"), "unexpected error: {error}");

    let (file, package, sha, major, display) =
        expect_graph(graph.resolve("vendor/http/client@2", None, false, &IO));
    assert_eq!(file, pack_v2.join("vendor/http/client.zio"));
    assert_eq!(package, "vendor/http");
    assert_eq!(sha, "sha-2");
    assert_eq!(major, 2);
    assert_eq!(display, vec!["vendor", "http", "client@2"]);

    // Explicit @major disambiguates: the other major is reachable.
    let (file, _, _, major, display) =
        expect_graph(graph.resolve("vendor/http/client@1", None, false, &IO));
    assert_eq!(file, pack_v1.join("vendor/http/client.zio"));
    assert_eq!(major, 1);
    assert_eq!(display, vec!["vendor", "http", "client@1"]);

    // One declared major: the unversioned spelling resolves to it.
    let single = graph_of(
        vec![pack(
            "vendor/http@2",
            "vendor/http",
            2,
            "sha-2",
            pack_v2.clone(),
        )],
        &[("http", "vendor/http@2")],
        None,
    );
    let (file, _, _, _, _) = expect_graph(single.resolve("vendor/http/client", None, false, &IO));
    assert_eq!(file, pack_v2.join("vendor/http/client.zio"));
}

#[test]
fn undeclared_pack_is_refused_even_when_root_granted() {
    let root = tmp_root("undeclared");
    let pack_http = root.join("packs/vendor/http/2.0.0");
    let pack_json = root.join("packs/vendor/json/1.0.0");
    write_file(&pack_http.join("vendor/http/client.zio"), "(def two 2)\n");
    write_file(&pack_json.join("vendor/json/codec.zio"), "(def codec 1)\n");
    // Only http is a declared root; json is locked (a transitive pack
    // dep) but the requiring scope never declared it.
    let graph = graph_of(
        vec![
            pack("vendor/http@2", "vendor/http", 2, "sha-2", pack_http),
            pack("vendor/json@1", "vendor/json", 1, "sha-json", pack_json),
        ],
        &[("http", "vendor/http@2")],
        None,
    );
    let error = error_text(graph.resolve("vendor/json/codec", None, false, &IO));
    assert!(
        error.contains("not a declared dependency"),
        "unexpected error: {error}"
    );
}

#[test]
fn pack_modules_need_edges_only_for_other_packages() {
    let root = tmp_root("own");
    let pack_http = root.join("packs/vendor/http/2.0.0");
    let pack_json = root.join("packs/vendor/json/1.0.0");
    write_file(&pack_http.join("vendor/http/client.zio"), "(def two 2)\n");
    write_file(&pack_http.join("vendor/http/util.zio"), "(def u 1)\n");
    write_file(&pack_json.join("vendor/json/codec.zio"), "(def codec 1)\n");
    let mut http = pack(
        "vendor/http@2",
        "vendor/http",
        2,
        "sha-2",
        pack_http.clone(),
    );
    http.1
        .deps
        .insert("json".to_string(), "vendor/json@1".to_string());
    let graph = graph_of(
        vec![
            http,
            pack(
                "vendor/json@1",
                "vendor/json",
                1,
                "sha-json",
                pack_json.clone(),
            ),
        ],
        &[],
        None,
    );
    let inside = pack_http.join("vendor/http");

    // A pack module's own package needs no edge.
    let (file, _, _, _, _) =
        expect_graph(graph.resolve("vendor/http/util", Some(&inside), true, &IO));
    assert_eq!(file, pack_http.join("vendor/http/util.zio"));

    // A declared pack edge authorizes the child pack.
    let (file, package, _, _, _) =
        expect_graph(graph.resolve("vendor/json/codec", Some(&inside), true, &IO));
    assert_eq!(file, pack_json.join("vendor/json/codec.zio"));
    assert_eq!(package, "vendor/json");
}

#[test]
fn ambiguous_majors_demand_an_explicit_major() {
    let root = tmp_root("ambiguous");
    let pack_v2 = root.join("packs/vendor/http/2.0.0");
    let pack_v1 = root.join("packs/vendor/http/1.0.0");
    write_file(&pack_v2.join("vendor/http/client.zio"), "(def two 2)\n");
    write_file(&pack_v1.join("vendor/http/client.zio"), "(def one 1)\n");
    let graph = graph_of(
        vec![
            pack("vendor/http@2", "vendor/http", 2, "sha-2", pack_v2),
            pack("vendor/http@1", "vendor/http", 1, "sha-1", pack_v1),
        ],
        &[("http", "vendor/http@2"), ("old", "vendor/http@1")],
        None,
    );
    let error = error_text(graph.resolve("vendor/http/client", None, false, &IO));
    assert!(error.contains("majors"), "unexpected error: {error}");
}

#[test]
fn relative_paths_stay_inside_the_package_root() {
    let root = tmp_root("relative");
    let project = root.join("project");
    write_file(&project.join("demo/util.zio"), "(def u 1)\n");
    write_file(&project.join("common.zio"), "(def c 1)\n");
    write_file(&root.join("outside.zio"), "(def out 1)\n");
    let graph = graph_of(vec![], &[], Some(&project));
    let demo = project.join("demo");

    let (file, _, _, _, display) = expect_graph(graph.resolve("./util", Some(&demo), true, &IO));
    assert_eq!(file, project.join("demo/util.zio"));
    assert_eq!(display, vec!["demo", "util"]);

    let (file, _, _, _, _) = expect_graph(graph.resolve("../common", Some(&demo), true, &IO));
    assert_eq!(file, project.join("common.zio"));

    // `../..` escapes the package root — refused even though the file
    // exists outside.
    let error = error_text(graph.resolve("../../outside", Some(&demo), true, &IO));
    assert!(
        error.contains("outside the package root"),
        "unexpected error: {error}"
    );

    // Relative requires are a module-file capability.
    let error = error_text(graph.resolve("./util", Some(&demo), false, &IO));
    assert!(error.contains("module file"), "unexpected error: {error}");

    // A directory outside any package root gets no guessed root.
    let error = error_text(graph.resolve("./util", Some(&root), true, &IO));
    assert!(
        error.contains("does not guess a package root"),
        "unexpected error: {error}"
    );
}

#[test]
fn self_anchor_resolves_the_package_root() {
    let root = tmp_root("self");
    let project = root.join("project");
    std::fs::create_dir_all(project.join("demo")).expect("create demo dir");
    write_file(&project.join("config.zio"), "(def cfg 1)\n");
    let graph = graph_of(vec![], &[], Some(&project));
    let demo = project.join("demo");

    let (file, _, _, _, display) =
        expect_graph(graph.resolve("self/config", Some(&demo), false, &IO));
    assert_eq!(file, project.join("config.zio"));
    assert_eq!(display, vec!["config"]);

    // No module file of its own: the project root anchors the REPL.
    let (file, _, _, _, _) = expect_graph(graph.resolve("self/config", None, false, &IO));
    assert_eq!(file, project.join("config.zio"));

    // A bare script without a granted package root is refused, never
    // guessed.
    let bare = PackageGraph::default();
    let error = error_text(bare.resolve("self/config", Some(&root), false, &IO));
    assert!(
        error.contains("does not guess"),
        "unexpected error: {error}"
    );
    assert!(bare.resolve("self/config", None, false, &IO).is_err());
}

#[test]
fn plain_names_fall_back_to_the_legacy_loader() {
    let root = tmp_root("plain");
    let project = root.join("project");
    write_file(&project.join("demo/util.zio"), "(def u 1)\n");
    let graph = graph_of(vec![], &[], Some(&project));
    // A name no locked package claims is a plain module name: the
    // legacy granted-roots loader keeps resolving it.
    expect_plain(graph.resolve("demo/util", Some(&project), false, &IO));
    expect_plain(graph.resolve("std/str", None, false, &IO));
    // An @major suffix names locked packs only.
    let error = error_text(graph.resolve("demo/util@2", Some(&project), false, &IO));
    assert!(error.contains("@major"), "unexpected error: {error}");
}
