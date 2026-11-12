"""The binaries a node runs, as the Nix package builds them.

`node_binary` builds `binary` optimized (compilation_mode `opt`: opt-level 3,
no debug information, 16 codegen units from .bazelrc, where the Nix package
has LTO and one) with the web UI embedded (//bazel:embed_ui), and names it by
a symbolic link, so nothing is copied. For a node, build it for the node's
platform: `bazelisk build --config=linux_x86_64 //crates/anastrod:anastrod_node`.
"""

_EMBED_UI = "//bazel:embed_ui"

def _node_transition_impl(_settings, _attr):
    return {
        "//command_line_option:compilation_mode": "opt",
        _EMBED_UI: True,
    }

_node_transition = transition(
    implementation = _node_transition_impl,
    inputs = [],
    outputs = ["//command_line_option:compilation_mode", _EMBED_UI],
)

def _node_binary_impl(ctx):
    src = ctx.attr.binary[0][DefaultInfo].files_to_run.executable
    out = ctx.actions.declare_file(ctx.label.name)
    ctx.actions.symlink(output = out, target_file = src, is_executable = True)
    return [DefaultInfo(
        executable = out,
        files = depset([out]),
        runfiles = ctx.runfiles(files = [out, src]),
    )]

node_binary = rule(
    implementation = _node_binary_impl,
    attrs = {
        "binary": attr.label(mandatory = True, executable = True, cfg = _node_transition),
    },
    executable = True,
)
