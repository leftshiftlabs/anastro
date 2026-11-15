#!/usr/bin/env ruby
# frozen_string_literal: true

require "json"
require "pathname"
require "tmpdir"
require_relative "check-github-actions"

class GitObjectStoreQuota
  def initialize(path, budget)
    @path = Pathname(path).expand_path
    @budget = budget
  end

  def check!
    @budget.check!
    entries = 0
    bytes = 0
    packed_objects = 0
    loose_objects = 0
    stack = [@path]
    until stack.empty?
      directory = stack.pop
      directory.each_child do |entry|
        @budget.check!
        stat = entry.lstat
        entries += 1
        @budget.observe(:git_store_entries, entries)
        if stat.symlink?
          raise "temporary Git store contains a symlink"
        elsif stat.directory?
          stack << entry
        elsif stat.file?
          allocated = stat.respond_to?(:blocks) ? stat.blocks * 512 : stat.size
          file_bytes = [stat.size, allocated].max
          @budget.observe(:git_store_file_bytes, file_bytes)
          bytes += file_bytes
          @budget.observe(:git_store_bytes, bytes)
          relative = entry.relative_path_from(@path).each_filename.to_a
          if relative.length == 3 && relative[0] == "objects" && relative[1] == "pack"
            header = File.open(entry, "rb") { |file| file.read(12) }
            packed_objects += header.unpack1("x8N") if header&.bytesize == 12 && header.start_with?("PACK")
          elsif relative.length == 3 && relative[0] == "objects" &&
                /\A[0-9a-f]{2}\z/.match?(relative[1]) && /\A[0-9a-f]{38,62}\z/.match?(relative[2])
            loose_objects += 1
          end
        else
          raise "temporary Git store contains a special file"
        end
      rescue Errno::ENOENT
        # Git atomically renames pack and lock files while this scan runs.
        next
      end
    end
    @budget.observe(:git_fetched_objects, packed_objects + loose_objects)
    [entries, bytes]
  end
end

class TrustedGitObjects
  GIT = RepositoryWorkflowSecurityChecker::GIT
  SAFE_ENV = RepositoryWorkflowSecurityChecker::SAFE_ENV.merge(
    "GIT_PROTOCOL_FROM_USER" => "0"
  ).freeze
  GIT_CONFIG = (RepositoryWorkflowSecurityChecker::GIT_CONFIG + [
    "-c", "advice.detachedHead=false",
    "-c", "core.askPass=/usr/bin/false",
    "-c", "core.deltaBaseCacheLimit=8m",
    "-c", "credential.helper=",
    "-c", "fetch.fsckObjects=true",
    "-c", "fetch.unpackLimit=1",
    "-c", "http.extraHeader=",
    "-c", "http.lowSpeedLimit=1",
    "-c", "http.lowSpeedTime=5",
    "-c", "http.maxRequests=2",
    "-c", "init.templateDir=",
    "-c", "pack.deltaCacheSize=8m",
    "-c", "pack.threads=1",
    "-c", "pack.windowMemory=8m",
    "-c", "protocol.ext.allow=never",
    "-c", "protocol.file.allow=never",
    "-c", "protocol.version=2",
    "-c", "submodule.recurse=false",
    "-c", "transfer.fsckObjects=true"
  ]).freeze
  OBJECT_NAME = /\A[0-9a-f]{40,64}\z/

  attr_reader :git_dir

  def self.from_worktree(root, budget: WorkflowResourceBudget.new)
    budget.check!
    output = run_initial(budget, "-C", Pathname(root).expand_path.to_s, "rev-parse", "--absolute-git-dir")
    new(output.chomp, budget: budget)
  end

  def self.initialize_bare(path, budget: WorkflowResourceBudget.new)
    budget.check!
    expanded = Pathname(path).expand_path
    run_initial(budget, "init", "--bare", "--quiet", expanded.to_s)
    new(expanded, budget: budget, watch_store: true)
  end

  def self.run_initial(budget, *arguments)
    run_git(budget, *arguments)
  end

  def self.run_git(budget, *arguments, watch: nil)
    stdout, stderr, status = BoundedGitCommand.run(
      SAFE_ENV,
      [GIT, "--no-pager", *GIT_CONFIG, *arguments],
      budget,
      watch: watch
    )
    return stdout if status.success?

    detail = stderr.lines.first.to_s.strip
    raise "trusted Git command failed with exit #{status.exitstatus}#{detail.empty? ? "" : ": #{detail}"}"
  end

  def initialize(git_dir, budget: WorkflowResourceBudget.new, watch_store: false)
    @budget = budget
    @budget.check!
    @git_dir = Pathname(git_dir).expand_path
    stat = @git_dir.lstat
    raise "Git object directory is not a trusted directory" unless stat.directory? && !stat.symlink?

    @store_quota = GitObjectStoreQuota.new(@git_dir, @budget) if watch_store
    @store_quota&.check!
  end

  def run(*arguments)
    self.class.run_git(@budget, "--git-dir=#{git_dir}", *arguments, watch: @store_quota&.method(:check!))
  end

  def resolve_commit(name)
    raise "commit is not an immutable object name" unless OBJECT_NAME.match?(name)

    resolved = run("rev-parse", "--verify", "#{name}^{commit}").chomp
    raise "commit resolved to a different object" unless resolved == name.downcase

    resolved
  end

  def tree_entries(commit, paths)
    output = run("ls-tree", "-z", commit, "--", *paths.map { |path| ":(literal)#{path}" })
    requested = paths.to_h { |path| [path, true] }
    entries = {}
    output.split("\0", -1).reject(&:empty?).each do |record|
      match = /\A([0-7]{6}) ([a-z]+) ([0-9a-f]{40,64})\t(.*)\z/m.match(record)
      raise "Git returned an invalid protected-path entry" unless match

      mode, type, object, path = match.captures
      raise "Git returned an unrequested protected path #{path.inspect}" unless requested.key?(path)
      raise "Git returned multiple entries for #{path.inspect}" if entries.key?(path)

      consume_tree_path(path)
      entries[path] = [mode, type, object]
    end
    entries
  end

  def tree_children(commit, path)
    entry = tree_entries(commit, [path])[path]
    return {} if entry.nil? || entry[1] != "tree"

    output = run("ls-tree", "-z", entry[2])
    entries = {}
    output.split("\0", -1).reject(&:empty?).each do |record|
      match = /\A([0-7]{6}) ([a-z]+) ([0-9a-f]{40,64})\t([^\/]*)\z/m.match(record)
      raise "Git returned an invalid protected-directory entry" unless match

      mode, type, object, name = match.captures
      child = "#{path}/#{name}"
      raise "Git returned multiple entries for #{child.inspect}" if entries.key?(child)

      consume_tree_path(child)
      entries[child] = [mode, type, object]
    end
    entries
  end

  def tree_root_entries(commit)
    output = run("ls-tree", "-z", commit)
    entries = {}
    output.split("\0", -1).reject(&:empty?).each do |record|
      match = /\A([0-7]{6}) ([a-z]+) ([0-9a-f]{40,64})\t([^\/]*)\z/m.match(record)
      raise "Git returned an invalid root tree entry" unless match

      mode, type, object, name = match.captures
      utf8_name = name.dup.force_encoding(Encoding::UTF_8)
      name = utf8_name if utf8_name.valid_encoding?
      raise "Git returned multiple root entries for #{name.inspect}" if entries.key?(name)

      consume_tree_path(name)
      entries[name] = [mode, type, object]
    end
    entries
  end

  def fetch_pull_request(repository, number)
    unless /\A[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?\/[A-Za-z0-9_.-]+\z/.match?(repository)
      raise "repository has an invalid GitHub identity"
    end
    raise "pull request number is invalid" unless number.is_a?(Integer) && number.positive?

    # This gate only supports public repositories. SAFE_ENV removes tokens and
    # credential helpers, so the candidate transfer is anonymous and cannot
    # inherit GITHUB_TOKEN from the trusted workflow process.
    url = "https://github.com/#{repository}.git"
    ref = "refs/pull/#{number}/head"
    destination = "refs/t3-candidate/head"
    fetch_exact_ref(url, ref, destination)
  end

  def fetch_exact_ref(url, ref, destination = "refs/t3-candidate/head")
    # Fetch one complete snapshot at depth one. A partial/promisor clone would
    # let later object reads start hidden network transfers, while an unshallow
    # fetch would trust attacker parent topology. Oversized snapshots are
    # rejected by the live object-store watcher instead.
    run(
      "fetch", "--quiet", "--force", "--depth=1", "--no-tags", "--no-write-fetch-head",
      "--no-recurse-submodules", url, "+#{ref}:#{destination}"
    )
    run("rev-parse", "--verify", "#{destination}^{commit}").chomp
  end

  def audit_commit(commit)
    object_output = run(
      "cat-file", "--batch-all-objects",
      "--batch-check=%(objectname) %(objecttype) %(objectsize)"
    )
    found_commit = false
    object_output.each_line do |line|
      match = /\A([0-9a-f]{40,64}) ([a-z]+) ([0-9]+)\n\z/.match(line)
      raise "Git returned invalid fetched-object metadata" unless match

      size = Integer(match[3], 10)
      @budget.consume(:git_fetched_objects)
      @budget.consume(:git_fetched_object_bytes, size)
      @budget.observe(:git_object_size, size)
      found_commit = true if match[1] == commit && match[2] == "commit"
    end
    raise "fetched commit is missing from the temporary object store" unless found_commit

    verify_pack_depths

    tree_output = run("ls-tree", "-r", "-z", "-l", "--full-tree", commit)
    tree_output.split("\0", -1).reject(&:empty?).each do |record|
      match = /\A([0-7]{6}) ([a-z]+) ([0-9a-f]{40,64}) +(?:[0-9]+|-)\t(.*)\z/m.match(record)
      raise "Git returned an invalid candidate tree entry" unless match

      consume_tree_path(match[4])
    end
    @store_quota&.check!
  rescue ArgumentError
    raise "Git returned an invalid fetched-object size"
  end

  private

  def verify_pack_depths
    pack_directory = @git_dir.join("objects", "pack")
    return unless pack_directory.directory?

    pack_directory.each_child do |entry|
      next unless /\Apack-[0-9a-f]{40,64}\.idx\z/.match?(entry.basename.to_s)

      stat = entry.lstat
      raise "temporary Git pack index is not a regular file" unless stat.file? && !stat.symlink?

      output = run("verify-pack", "-v", entry.to_s)
      output.each_line do |line|
        next unless line.match?(/\A[0-9a-f]{40,64} /)

        fields = line.split
        unless fields.length.between?(5, 7) && /\A[0-9a-f]{40,64}\z/.match?(fields[0])
          raise "Git returned invalid pack verification output"
        end
        depth = fields.length == 7 ? Integer(fields[5], 10) : 0
        @budget.observe(:git_delta_depth, depth)
      end
    end
  rescue ArgumentError
    raise "Git returned an invalid pack delta depth"
  end

  def consume_tree_path(path)
    @budget.consume(:git_tree_entries)
    @budget.observe(:git_tree_depth, path.split("/", -1).length)
  end
end

class PullRequestWorkflowSecurityChecker
  WORKFLOW_TRUST_ANCHORS = %w[
    .github/workflows/pr-workflow-security.yml
    scripts/check-github-actions.rb
    scripts/check-github-actions.sh
    scripts/check-pull-request-actions.rb
    scripts/check-pull-request-actions.sh
    scripts/test-check-github-actions.rb
    scripts/test-pull-request-actions.rb
  ].freeze

  # Cargo metadata, cargo-deny, the release regression, and cargo check consume
  # these manifests. Keep their dependency graph base-owned so a candidate
  # cannot make the security job inspect a different graph from the reviewed
  # one. The value records Cargo's build setting for each package manifest.
  # `:implicit` means Cargo auto-discovers build.rs, `:disabled` means
  # `build = false`, and a String is an explicit custom-build target.
  # Keep the namespace independent from the manifest map. The production
  # correspondence test requires an audited update to both lists.
  RUST_SECURITY_CRATE_CHILDREN = %w[
    crates/agent-proto
    crates/agents-client
    crates/anastroctl
    crates/anastrod
    crates/api-types
    crates/api
    crates/config
    crates/db
    crates/dwfs-control
    crates/dwfs-engine
    crates/dwfs-frontends
    crates/dwfsd
    crates/fakehost
    crates/guest
    crates/hardware
    crates/hostagent
    crates/inference
    crates/integrations
    crates/iroh-transport
    crates/keyd
    crates/netwatch
    crates/nfsserve
    crates/objects
    crates/objstore
    crates/scheduler
    crates/secretd
    crates/telemetry
    crates/xtask
  ].freeze
  RUST_SECURITY_PACKAGE_BUILDS = {
    "crates/agent-proto/Cargo.toml" => :implicit,
    "crates/agents-client/Cargo.toml" => :implicit,
    "crates/anastroctl/Cargo.toml" => :implicit,
    "crates/anastrod/Cargo.toml" => :implicit,
    "crates/api-types/Cargo.toml" => :implicit,
    "crates/api/Cargo.toml" => :implicit,
    "crates/config/Cargo.toml" => :implicit,
    "crates/db/Cargo.toml" => :implicit,
    "crates/dwfs-control/Cargo.toml" => :implicit,
    "crates/dwfs-engine/Cargo.toml" => :implicit,
    "crates/dwfs-frontends/Cargo.toml" => :implicit,
    "crates/dwfsd/Cargo.toml" => :implicit,
    "crates/fakehost/Cargo.toml" => :implicit,
    "crates/guest/Cargo.toml" => :implicit,
    "crates/hardware/Cargo.toml" => :implicit,
    "crates/hostagent/Cargo.toml" => :implicit,
    "crates/inference/Cargo.toml" => :implicit,
    "crates/integrations/Cargo.toml" => :implicit,
    "crates/iroh-transport/Cargo.toml" => :implicit,
    "crates/keyd/Cargo.toml" => :implicit,
    "crates/netwatch/Cargo.toml" => "build.rs",
    "crates/nfsserve/Cargo.toml" => :disabled,
    "crates/objects/Cargo.toml" => :implicit,
    "crates/objstore/Cargo.toml" => :implicit,
    "crates/scheduler/Cargo.toml" => :implicit,
    "crates/secretd/Cargo.toml" => :implicit,
    "crates/telemetry/Cargo.toml" => :implicit,
    "crates/xtask/Cargo.toml" => :implicit,
    "desktop/Cargo.toml" => :implicit
  }.freeze
  RUST_SECURITY_MANIFESTS = [
    "Cargo.toml",
    *RUST_SECURITY_PACKAGE_BUILDS.keys
  ].freeze

  RUST_SECURITY_IMPLICIT_BUILD_SCRIPTS = RUST_SECURITY_PACKAGE_BUILDS.each_with_object([]) do |(manifest, build), paths|
    paths << File.join(File.dirname(manifest), "build.rs") if build == :implicit
  end.freeze
  RUST_SECURITY_CUSTOM_BUILD_SCRIPTS = RUST_SECURITY_PACKAGE_BUILDS.each_with_object([]) do |(manifest, build), paths|
    paths << File.join(File.dirname(manifest), build) if build.is_a?(String)
  end.freeze
  RUST_SECURITY_BUILD_SCRIPT_PATHS = (
    RUST_SECURITY_IMPLICIT_BUILD_SCRIPTS + RUST_SECURITY_CUSTOM_BUILD_SCRIPTS
  ).uniq.freeze
  RUST_SECURITY_EXISTING_BUILD_SCRIPTS = %w[
    crates/agents-client/build.rs
    crates/api/build.rs
    crates/db/build.rs
    crates/netwatch/build.rs
    desktop/build.rs
  ].freeze

  RUSTSEC_CHECKS = %w[
    scripts/check-rustsec.sh
    scripts/check-rustsec-2024-0370.sh
    scripts/check-rustsec-2024-0429.sh
    scripts/check-rustsec-2024-0436.sh
    scripts/check-rustsec-2026-0215.sh
    scripts/check-rustsec-2026-0370-0372.sh
    scripts/check-rustsec-2026-0374.sh
  ].freeze

  RUST_SECURITY_FILES = (
    RUST_SECURITY_MANIFESTS +
    RUSTSEC_CHECKS +
    %w[
      Cargo.lock
      deny.toml
      desktop/Cargo.lock
      rust-toolchain.toml
      scripts/check-cargo-cache-size.sh
      scripts/run-rustsec-2024-0429-regression.sh
      scripts/rustsec_2024_0429.py
      scripts/test-check-rustsec-2024-0429.py
    ]
  ).freeze

  # Comparing a directory's tree object covers every descendant, including
  # additions, deletions, renames, modes, symlinks, and nested substitutions.
  RUST_SECURITY_TREES = %w[
    .cargo
    desktop/security-tests/glib-variant-str-iter
    third_party/glib-0.18.5
    third_party/gtk3-macros/glib-macros-0.18.5
    third_party/gtk3-macros/gtk3-macros-0.18.2
    third_party/yrs
  ].freeze

  PROTECTED_PATHS = (
    WORKFLOW_TRUST_ANCHORS + RUST_SECURITY_FILES + RUST_SECURITY_TREES
  ).uniq.freeze
  RUSTSEC_CHECK_NAME = /\Acheck-rustsec(?:-[^\/]*)?\.sh\z/

  attr_reader :errors

  def initialize(
    trusted_root:,
    trusted_commit:,
    candidate_git_dir:,
    candidate_commit:,
    local_action_policies: WorkflowSecurityChecker::APPROVED_LOCAL_ACTIONS,
    budget: WorkflowResourceBudget.new
  )
    @trusted_root = Pathname(trusted_root).expand_path
    @trusted_commit = trusted_commit
    @candidate_git_dir = Pathname(candidate_git_dir).expand_path
    @candidate_commit = candidate_commit
    @local_action_policies = local_action_policies
    @budget = budget
    @errors = []
  end

  def check
    @budget.check!
    trusted = TrustedGitObjects.from_worktree(@trusted_root, budget: @budget)
    trusted.resolve_commit(@trusted_commit)
    candidate = TrustedGitObjects.new(@candidate_git_dir, budget: @budget, watch_store: true)
    candidate.resolve_commit(@candidate_commit)

    expected_entries = trusted.tree_entries(@trusted_commit, PROTECTED_PATHS)
    actual_entries = candidate.tree_entries(@candidate_commit, PROTECTED_PATHS)
    PROTECTED_PATHS.each do |path|
      expected = expected_entries[path]
      actual = actual_entries[path]
      if expected.nil?
        errors << "trusted base is missing protected path #{path.inspect}"
      elsif actual.nil?
        errors << "candidate deletes protected path #{path.inspect}"
      elsif actual != expected
        errors << "candidate modifies protected path #{path.inspect}"
      end
    end

    compare_cargo_workspace_namespace(trusted, candidate)
    compare_rustsec_check_namespace(trusted, candidate)
    compare_cargo_build_scripts(trusted, candidate)
    compare_rustup_toolchain_namespace(trusted, candidate)

    errors.concat(
      RepositoryWorkflowSecurityChecker.new(
        @trusted_root,
        git_dir: @candidate_git_dir,
        commit: @candidate_commit,
        object_only: true,
        local_action_policies: @local_action_policies,
        budget: @budget
      ).check
    )
    errors.uniq!
    errors
  rescue WorkflowResourceBudget::Exceeded
    errors << @budget.failure_message unless errors.include?(@budget.failure_message)
    errors
  rescue SystemCallError, RuntimeError => error
    errors << "pull request could not be inspected safely: #{error.message}"
    errors
  end

  private

  def compare_cargo_workspace_namespace(trusted, candidate)
    expected_paths = RUST_SECURITY_CRATE_CHILDREN.to_h { |path| [path, true] }
    trusted_children = trusted.tree_children(@trusted_commit, "crates")
    candidate_children = candidate.tree_children(@candidate_commit, "crates")

    (trusted_children.keys | candidate_children.keys | expected_paths.keys).sort.each do |path|
      trusted_entry = trusted_children[path]
      candidate_entry = candidate_children[path]
      unless expected_paths.key?(path)
        errors << if trusted_entry.nil?
          "candidate adds protected workspace path #{path.inspect}"
        else
          "trusted base has an unaudited workspace path #{path.inspect}"
        end
        next
      end

      if trusted_entry.nil?
        errors << "trusted base is missing protected workspace path #{path.inspect}"
      elsif trusted_entry.first(2) != ["040000", "tree"]
        errors << "trusted base changes protected workspace path type #{path.inspect}"
      elsif candidate_entry.nil?
        errors << "candidate deletes protected workspace path #{path.inspect}"
      elsif candidate_entry.first(2) != trusted_entry.first(2)
        # Ignore the tree object ID. Source edits below an admitted package are
        # expected, but replacing its directory with a blob or gitlink is not.
        errors << "candidate changes protected workspace path type #{path.inspect}"
      end
    end
  end

  def compare_rustsec_check_namespace(trusted, candidate)
    expected = trusted.tree_children(@trusted_commit, "scripts").select do |path, _entry|
      RUSTSEC_CHECK_NAME.match?(File.basename(path))
    end
    actual = candidate.tree_children(@candidate_commit, "scripts").select do |path, _entry|
      RUSTSEC_CHECK_NAME.match?(File.basename(path))
    end

    (expected.keys | actual.keys).sort.each do |path|
      if !expected.key?(path)
        errors << "candidate adds protected path #{path.inspect}"
      elsif !actual.key?(path)
        errors << "candidate deletes protected path #{path.inspect}"
      elsif actual[path] != expected[path]
        errors << "candidate modifies protected path #{path.inspect}"
      end
    end
  end

  def compare_cargo_build_scripts(trusted, candidate)
    expected = trusted.tree_entries(@trusted_commit, RUST_SECURITY_BUILD_SCRIPT_PATHS)
    actual = candidate.tree_entries(@candidate_commit, RUST_SECURITY_BUILD_SCRIPT_PATHS)

    RUST_SECURITY_BUILD_SCRIPT_PATHS.each do |path|
      trusted_entry = expected[path]
      candidate_entry = actual[path]
      if trusted_entry.nil? && !candidate_entry.nil?
        errors << "candidate adds protected path #{path.inspect}"
      elsif !trusted_entry.nil? && candidate_entry.nil?
        errors << "candidate deletes protected path #{path.inspect}"
      elsif trusted_entry != candidate_entry
        errors << "candidate modifies protected path #{path.inspect}"
      end
    end
  end

  def compare_rustup_toolchain_namespace(trusted, candidate)
    expected = rustup_toolchain_entries(trusted.tree_root_entries(@trusted_commit))
    actual = rustup_toolchain_entries(candidate.tree_root_entries(@candidate_commit))

    (expected.keys | actual.keys).sort_by(&:b).each do |path|
      if !expected.key?(path)
        errors << "candidate adds protected path #{path.inspect}"
      elsif !actual.key?(path)
        errors << "candidate deletes protected path #{path.inspect}"
      elsif actual[path] != expected[path]
        errors << "candidate modifies protected path #{path.inspect}"
      end
    end
  end

  def rustup_toolchain_entries(entries)
    entries.select do |path, _entry|
      WorkflowSecurityChecker.rustup_toolchain_override_name(path)
    end
  end
end

class PullRequestWorkflowSecurityRunner
  MAX_EVENT_BYTES = 8 * 1024 * 1024

  attr_reader :budget

  def initialize(trusted_root, event_path, budget: WorkflowResourceBudget.new)
    @trusted_root = Pathname(trusted_root).expand_path
    @event_path = Pathname(event_path).expand_path
    @budget = budget
  end

  def run
    @budget.check!
    event = read_event
    pull_request = required_hash(event, "pull_request")
    repository = required_hash(event, "repository")
    base = required_hash(pull_request, "base")
    head = required_hash(pull_request, "head")
    base_repository = required_hash(base, "repo")

    repository_name = required_string(repository, "full_name")
    base_repository_name = required_string(base_repository, "full_name")
    default_branch = required_string(repository, "default_branch")
    base_ref = required_string(base, "ref")
    raise "pull request does not target this repository" unless repository_name == base_repository_name
    raise "trusted workflow requires the main default branch" unless default_branch == "main" && base_ref == "main"

    number = event.fetch("number")
    raise "pull request number is invalid" unless number.is_a?(Integer) && number.positive?

    base_commit = immutable_name(required_string(base, "sha"), "base commit")
    candidate_commit = immutable_name(required_string(head, "sha"), "candidate commit")
    trusted = TrustedGitObjects.from_worktree(@trusted_root, budget: @budget)
    trusted.resolve_commit(base_commit)
    checked_out = trusted.run("rev-parse", "--verify", "HEAD^{commit}").chomp
    raise "trusted checkout does not match the event base commit" unless checked_out == base_commit

    @budget.check!
    Dir.mktmpdir("trusted-pr-objects") do |directory|
      candidate = TrustedGitObjects.initialize_bare(directory, budget: @budget)
      fetched = candidate.fetch_pull_request(repository_name, number)
      raise "pull request moved after this event; rerun the check" unless fetched == candidate_commit
      candidate.audit_commit(candidate_commit)

      errors = PullRequestWorkflowSecurityChecker.new(
        trusted_root: @trusted_root,
        trusted_commit: base_commit,
        candidate_git_dir: directory,
        candidate_commit: candidate_commit,
        budget: @budget
      ).check
      return errors
    end
  rescue WorkflowResourceBudget::Exceeded
    [@budget.failure_message]
  rescue KeyError, JSON::ParserError, SystemCallError, RuntimeError => error
    ["pull request could not be inspected safely: #{error.message}"]
  end

  private

  def read_event
    stat = @event_path.lstat
    raise "event payload is not a regular file" unless stat.file? && !stat.symlink?
    raise "event payload exceeds #{MAX_EVENT_BYTES} bytes" if stat.size > MAX_EVENT_BYTES

    flags = File::RDONLY
    flags |= File::NOFOLLOW if defined?(File::NOFOLLOW)
    File.open(@event_path, flags) do |file|
      source = file.read(MAX_EVENT_BYTES + 1)
      raise "event payload exceeds #{MAX_EVENT_BYTES} bytes" if source.bytesize > MAX_EVENT_BYTES
      @budget.consume(:event_bytes, source.bytesize)

      JSON.parse(source)
    end
  end

  def required_hash(parent, name)
    value = parent.fetch(name)
    raise "event field #{name.inspect} is not an object" unless value.is_a?(Hash)

    value
  end

  def required_string(parent, name)
    value = parent.fetch(name)
    raise "event field #{name.inspect} is not a string" unless value.is_a?(String)

    value
  end

  def immutable_name(value, label)
    raise "#{label} is not an immutable object name" unless TrustedGitObjects::OBJECT_NAME.match?(value)

    value.downcase
  end
end

if $PROGRAM_NAME == __FILE__
  root = ARGV.fetch(0)
  event_path = ARGV.fetch(1)
  errors = PullRequestWorkflowSecurityRunner.new(root, event_path).run

  if errors.empty?
    puts "pull request workflow security: all checks passed"
  else
    errors.each { |error| warn "pull request workflow security: #{error}" }
    warn "pull request workflow security: #{errors.length} error(s) found"
    exit 1
  end
end
