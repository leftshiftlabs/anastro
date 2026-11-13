"""Builds a Cargo package's targets the way Cargo does.

A package's BUILD.bazel calls cargo_package(). The package's facts (version,
targets, features, path dependencies, its build script) come from
bazel/workspace.bzl, which scripts/bazel-sync.sh derives from `cargo
metadata`; its third-party dependencies come from its Cargo.toml through
crate_universe; and its sources are globbed. So a BUILD file changes only for
what Cargo knows by convention and Bazel must be told: which files outside
`src/` a target reads.
"""

load("@crates//:defs.bzl", "aliases", "all_crate_deps")
load("@rules_rust//cargo:defs.bzl", "cargo_build_script")
load("@rules_rust//rust:defs.bzl", "rust_binary", "rust_library", "rust_test")
load(":workspace.bzl", "CRATES", "WORKSPACE_RUSTC_FLAGS")

def cargo_package(
        compile_data = [],
        test_data = [],
        test_env = {},
        build_script_env = {},
        build_script_data = [],
        test_tags = {},
        visibility = ["//visibility:public"]):
    """Declares the library, binaries, examples, build script and tests of
    the Cargo package here.

    Targets, with <lib> the library's crate name:
      <lib>                 the library
      <lib>_lib_test        its unit tests
      <bin>                 each binary, under Cargo's name for it
      <bin>_bin_test        each binary's unit tests
      <test>                each integration test, under its name
      <example>_example     each example
      build_script          the build script, when there is one

    Args:
      compile_data: files outside `src/` the library and binaries read while
        they compile (include_str!, sqlx::migrate!).
      test_data: files the tests read while they run. Paths built from
        CARGO_MANIFEST_DIR resolve as they do under Cargo.
      test_env: environment variables for every test.
      build_script_env: environment for the build script ($(execpath) works).
      build_script_data: files the build script reads.
      test_tags: {test name: [tags]}, e.g. `manual` for a test that needs
        what a sandbox lacks.
      visibility: the library's and binaries' visibility.
    """
    package = native.package_name()
    crate = CRATES[package]

    rustc_env = {
        # rules_rust's default is the sandbox's absolute path at compile
        # time: gone when a test runs, and different in every build, so it
        # would poison the shared cache. The package's path from the
        # workspace root is stable, and both rustc and the tests run from
        # the workspace root.
        "CARGO_MANIFEST_DIR": package,
        "CARGO_PKG_NAME": crate["name"],
        "CARGO_PKG_VERSION": crate["version"],
        "CARGO_PKG_LICENSE": crate["license"],
        # No cargo runs under Bazel.
        "CARGO": "/nonexistent/cargo-under-bazel",
    }
    check_cfg = [
        "--check-cfg=cfg(docsrs,test)",
        "--check-cfg=cfg(feature,values(%s))" % ",".join(['"%s"' % f for f in crate["declared_features"]]),
    ]
    rustc_flags = WORKSPACE_RUSTC_FLAGS + check_cfg + select({
        # Cargo's dev profile keeps line tables, which panics and
        # backtraces use.
        "//bazel:fastbuild": ["-Cdebuginfo=line-tables-only"],
        "//conditions:default": [],
    })
    common = dict(
        aliases = aliases(),
        edition = crate["edition"],
        version = crate["version"],
        rustc_env = rustc_env,
        rustc_flags = rustc_flags,
        crate_features = crate["features"],
    )

    build_deps = []
    if crate["build_script"]:
        cargo_build_script(
            name = "build_script",
            srcs = [crate["build_script"]],
            crate_root = crate["build_script"],
            build_script_env = build_script_env,
            data = build_script_data,
            edition = crate["edition"],
            deps = all_crate_deps(build = True),
            proc_macro_deps = all_crate_deps(build_proc_macro = True),
            rustc_flags = WORKSPACE_RUSTC_FLAGS + check_cfg,
            version = crate["version"],
        )
        build_deps = [":build_script"]

    normal_deps = crate["deps"] + all_crate_deps(normal = True) + build_deps
    macros = all_crate_deps(proc_macro = True)
    dev_deps = crate["dev_deps"] + all_crate_deps(normal_dev = True)
    dev_macros = all_crate_deps(proc_macro_dev = True)
    # Tests and examples see dev-dependencies too. Preserve Cargo's names
    # when a dev-dependency renames another version of a normal dependency.
    test_aliases = aliases(normal = True, normal_dev = True, proc_macro = True, proc_macro_dev = True)
    lib = crate["lib"]
    lib_deps = [":" + lib] if lib else []

    srcs = native.glob(["src/**/*.rs"])
    src_data = native.glob(["src/**"], exclude = ["src/**/*.rs"], allow_empty = True) + compile_data

    # Every test may read its crate's own files, as tests under Cargo do.
    own_files = native.glob(
        ["src/**", "tests/**", "examples/**", "proptest-regressions/**"],
        allow_empty = True,
    ) + ["Cargo.toml"]

    # An integration test finds the crate's binaries as Cargo tells it,
    # by CARGO_BIN_EXE_<name>, relative to where tests run.
    bin_env = {"CARGO_BIN_EXE_" + b: "$(rootpath :%s)" % b for b in crate["bins"]}
    bin_labels = [":" + b for b in crate["bins"]]

    def test_kwargs(name, integration = False):
        return dict(
            common,
            aliases = test_aliases,
            compile_data = srcs + src_data + (bin_labels if integration else []),
            data = own_files + test_data + (bin_labels if integration else []),
            env = test_env,
            rustc_env = rustc_env | (bin_env if integration else {}),
            tags = test_tags.get(name, []),
        )

    if lib:
        rust_library(
            name = lib,
            srcs = srcs,
            compile_data = src_data,
            crate_name = lib,
            crate_root = crate["lib_root"],
            proc_macro_deps = macros,
            visibility = visibility,
            deps = normal_deps,
            **common
        )
        _test(
            name = lib + "_lib_test",
            crate = ":" + lib,
            proc_macro_deps = dev_macros,
            deps = dev_deps,
            **test_kwargs(lib + "_lib_test")
        )

    for bin, root in crate["bins"].items():
        rust_binary(
            name = bin,
            srcs = srcs,
            compile_data = src_data,
            crate_root = root,
            proc_macro_deps = macros,
            visibility = visibility,
            deps = lib_deps + normal_deps,
            **common
        )
        _test(
            name = bin + "_bin_test",
            srcs = srcs,
            crate_name = bin.replace("-", "_"),
            crate_root = root,
            proc_macro_deps = macros + dev_macros,
            deps = lib_deps + normal_deps + dev_deps,
            **test_kwargs(bin + "_bin_test")
        )

    for example, root in crate["examples"].items():
        rust_binary(
            name = example + "_example",
            srcs = [root],
            crate_name = example.replace("-", "_"),
            crate_root = root,
            proc_macro_deps = macros + dev_macros,
            deps = lib_deps + normal_deps + dev_deps,
            **(common | {"aliases": test_aliases})
        )

    test_srcs = native.glob(["tests/**/*.rs"], allow_empty = True)
    for name, root in crate["tests"].items():
        _test(
            name = name,
            srcs = test_srcs,
            crate_name = name.replace("-", "_"),
            crate_root = root,
            proc_macro_deps = macros + dev_macros,
            deps = lib_deps + normal_deps + dev_deps,
            **test_kwargs(name, integration = True)
        )

def _test(name, **kwargs):
    rust_test(
        name = name,
        # Bazel's default is five minutes; a loaded machine needs more for
        # the database suites. CI sets its own (.bazelrc, ci).
        timeout = "long",
        **kwargs
    )
