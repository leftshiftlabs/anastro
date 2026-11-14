#!/usr/bin/env ruby
# frozen_string_literal: true

require "json"
require "open3"
require "pathname"
require "tmpdir"
require_relative "check-github-actions"

class TrustedGitObjects
  GIT = RepositoryWorkflowSecurityChecker::GIT
  SAFE_ENV = RepositoryWorkflowSecurityChecker::SAFE_ENV.merge(
    "GIT_PROTOCOL_FROM_USER" => "0"
  ).freeze
  GIT_CONFIG = (RepositoryWorkflowSecurityChecker::GIT_CONFIG + [
    "-c", "advice.detachedHead=false",
    "-c", "init.templateDir=",
    "-c", "protocol.ext.allow=never",
    "-c", "protocol.file.allow=never"
  ]).freeze
  OBJECT_NAME = /\A[0-9a-f]{40,64}\z/

  attr_reader :git_dir

  def self.from_worktree(root)
    output = run_initial("-C", Pathname(root).expand_path.to_s, "rev-parse", "--absolute-git-dir")
    new(output.chomp)
  end

  def self.initialize_bare(path)
    run_initial("init", "--bare", "--quiet", Pathname(path).expand_path.to_s)
    new(path)
  end

  def self.run_initial(*arguments)
    run_git(*arguments)
  end

  def self.run_git(*arguments)
    stdout, stderr, status = Open3.capture3(
      SAFE_ENV,
      GIT,
      "--no-pager",
      *GIT_CONFIG,
      *arguments,
      unsetenv_others: true,
      binmode: true
    )
    return stdout if status.success?

    detail = stderr.lines.first.to_s.strip
    raise "trusted Git command failed with exit #{status.exitstatus}#{detail.empty? ? "" : ": #{detail}"}"
  end

  def initialize(git_dir)
    @git_dir = Pathname(git_dir).expand_path
    stat = @git_dir.lstat
    raise "Git object directory is not a trusted directory" unless stat.directory? && !stat.symlink?
  end

  def run(*arguments)
    self.class.run_git("--git-dir=#{git_dir}", *arguments)
  end

  def resolve_commit(name)
    raise "commit is not an immutable object name" unless OBJECT_NAME.match?(name)

    resolved = run("rev-parse", "--verify", "#{name}^{commit}").chomp
    raise "commit resolved to a different object" unless resolved == name.downcase

    resolved
  end

  def tree_entry(commit, path)
    output = run("ls-tree", "-z", commit, "--", ":(literal)#{path}")
    records = output.split("\0", -1).reject(&:empty?)
    return if records.empty?
    raise "Git returned multiple entries for #{path.inspect}" unless records.length == 1

    match = /\A([0-7]{6}) ([a-z]+) ([0-9a-f]{40,64})\t(.*)\z/m.match(records.first)
    raise "Git returned an invalid entry for #{path.inspect}" unless match && match[4] == path

    match.captures.first(3)
  end

  def fetch_pull_request(repository, number)
    unless /\A[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?\/[A-Za-z0-9_.-]+\z/.match?(repository)
      raise "repository has an invalid GitHub identity"
    end
    raise "pull request number is invalid" unless number.is_a?(Integer) && number.positive?

    url = "https://github.com/#{repository}.git"
    ref = "refs/pull/#{number}/head"
    destination = "refs/t3-candidate/head"
    run(
      "fetch", "--quiet", "--force", "--no-tags", "--no-write-fetch-head",
      "--no-recurse-submodules", url, "+#{ref}:#{destination}"
    )
    run("rev-parse", "--verify", "#{destination}^{commit}").chomp
  end
end

class PullRequestWorkflowSecurityChecker
  PROTECTED_PATHS = %w[
    .github/workflows/pr-workflow-security.yml
    scripts/check-github-actions.rb
    scripts/check-github-actions.sh
    scripts/check-pull-request-actions.rb
    scripts/check-pull-request-actions.sh
    scripts/test-check-github-actions.rb
    scripts/test-pull-request-actions.rb
  ].freeze

  attr_reader :errors

  def initialize(trusted_root:, trusted_commit:, candidate_git_dir:, candidate_commit:)
    @trusted_root = Pathname(trusted_root).expand_path
    @trusted_commit = trusted_commit
    @candidate_git_dir = Pathname(candidate_git_dir).expand_path
    @candidate_commit = candidate_commit
    @errors = []
  end

  def check
    trusted = TrustedGitObjects.from_worktree(@trusted_root)
    trusted.resolve_commit(@trusted_commit)
    candidate = TrustedGitObjects.new(@candidate_git_dir)
    candidate.resolve_commit(@candidate_commit)

    PROTECTED_PATHS.each do |path|
      expected = trusted.tree_entry(@trusted_commit, path)
      actual = candidate.tree_entry(@candidate_commit, path)
      if expected.nil?
        errors << "trusted base is missing protected path #{path.inspect}"
      elsif actual.nil?
        errors << "candidate deletes protected path #{path.inspect}"
      elsif actual != expected
        errors << "candidate modifies protected path #{path.inspect}"
      end
    end

    errors.concat(
      RepositoryWorkflowSecurityChecker.new(
        @trusted_root,
        git_dir: @candidate_git_dir,
        commit: @candidate_commit,
        object_only: true
      ).check
    )
    errors.uniq!
    errors
  rescue SystemCallError, RuntimeError => error
    errors << "pull request could not be inspected safely: #{error.message}"
    errors
  end
end

class PullRequestWorkflowSecurityRunner
  MAX_EVENT_BYTES = 8 * 1024 * 1024

  def initialize(trusted_root, event_path)
    @trusted_root = Pathname(trusted_root).expand_path
    @event_path = Pathname(event_path).expand_path
  end

  def run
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
    trusted = TrustedGitObjects.from_worktree(@trusted_root)
    trusted.resolve_commit(base_commit)
    checked_out = trusted.run("rev-parse", "--verify", "HEAD^{commit}").chomp
    raise "trusted checkout does not match the event base commit" unless checked_out == base_commit

    Dir.mktmpdir("trusted-pr-objects") do |directory|
      candidate = TrustedGitObjects.initialize_bare(directory)
      fetched = candidate.fetch_pull_request(repository_name, number)
      raise "pull request moved after this event; rerun the check" unless fetched == candidate_commit

      errors = PullRequestWorkflowSecurityChecker.new(
        trusted_root: @trusted_root,
        trusted_commit: base_commit,
        candidate_git_dir: directory,
        candidate_commit: candidate_commit
      ).check
      return errors
    end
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
