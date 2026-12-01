#!/usr/bin/env ruby
# frozen_string_literal: true

# Psych is Ruby's standard YAML parser and is backed by libyaml. GitHub's
# Ubuntu runner image includes Ruby, so this checker does not install or fetch
# executable code. Parser documentation: https://ruby-doc.org/stdlib/libdoc/psych/rdoc/Psych.html

require "fiddle"
require "digest"
require "open3"
require "pathname"
require "psych"
require "timeout"

# The checker runs on GitHub's Ubuntu runner. Use the POSIX openat(2) API,
# which is also available on macOS, so every entry beneath .github is opened
# relative to an already pinned directory descriptor. O_NOFOLLOW makes the
# final component atomic with respect to symlink replacement.
module PosixOpenAt
  FUNCTION = Fiddle::Function.new(
    Fiddle::Handle::DEFAULT["openat"],
    [Fiddle::TYPE_INT, Fiddle::TYPE_VOIDP, Fiddle::TYPE_INT, Fiddle::TYPE_INT],
    Fiddle::TYPE_INT
  )
  FLAGS = File::RDONLY | File::NONBLOCK | File::NOFOLLOW

  module_function

  def open(directory_fd, name)
    fd = FUNCTION.call(directory_fd, name, FLAGS, 0)
    raise SystemCallError.new("openat #{name.dump}", Fiddle.last_error) if fd == -1

    io = IO.new(fd, "rb", autoclose: true)
    io.close_on_exec = true
    io
  end
end

class WorkflowResourceBudget
  class Exceeded < StandardError; end

  DEFAULT_LIMITS = {
    event_bytes: 8 * 1024 * 1024,
    yaml_files: 128,
    candidate_bytes: 16 * 1024 * 1024,
    directories: 256,
    filesystem_entries: 4_096,
    traversal_depth: 32,
    yaml_documents: 128,
    yaml_aliases: 64,
    ast_nodes: 50_000,
    scalar_bytes: 4 * 1024 * 1024,
    errors: 128,
    local_action_references: 128,
    recursive_manifests: 64,
    recursive_depth: 16,
    git_object_reads: 256,
    git_object_bytes: 16 * 1024 * 1024,
    subprocesses: 96,
    git_processes: 8,
    git_output_bytes: 16 * 1024 * 1024,
    git_tree_entries: 8_192,
    git_tree_depth: 64,
    git_fetched_objects: 4_096,
    git_fetched_object_bytes: 32 * 1024 * 1024,
    git_object_size: 16 * 1024 * 1024,
    git_delta_depth: 64,
    git_store_entries: 8_192,
    git_store_bytes: 32 * 1024 * 1024,
    git_store_file_bytes: 32 * 1024 * 1024,
    wall_seconds: 15
  }.freeze

  LABELS = {
    event_bytes: "event payload bytes",
    yaml_files: "checked YAML file count",
    candidate_bytes: "candidate YAML bytes",
    directories: "directory count",
    filesystem_entries: "filesystem entry count",
    traversal_depth: "directory traversal depth",
    yaml_documents: "YAML document count",
    yaml_aliases: "YAML alias count",
    ast_nodes: "aggregate YAML AST nodes",
    scalar_bytes: "aggregate YAML scalar bytes",
    errors: "reported error count",
    local_action_references: "local-action reference count",
    recursive_manifests: "recursive local-action manifest count",
    recursive_depth: "recursive local-action depth",
    git_object_reads: "Git object read count",
    git_object_bytes: "Git object bytes",
    subprocesses: "Git subprocess count",
    git_processes: "concurrent Git process count",
    git_output_bytes: "Git command output bytes",
    git_tree_entries: "Git tree entry count",
    git_tree_depth: "Git tree depth",
    git_fetched_objects: "fetched Git object count",
    git_fetched_object_bytes: "inflated fetched Git object bytes",
    git_object_size: "individual Git object bytes",
    git_delta_depth: "Git pack delta depth",
    git_store_entries: "temporary Git store entry count",
    git_store_bytes: "temporary Git store bytes",
    git_store_file_bytes: "individual temporary Git store file bytes",
    wall_seconds: "wall-clock seconds",
    cancellation: "cancellation"
  }.freeze

  attr_reader :limits, :failure_message

  def initialize(limits = {})
    unknown = limits.keys - DEFAULT_LIMITS.keys
    raise ArgumentError, "unknown workflow resource limits: #{unknown.join(', ')}" unless unknown.empty?

    @limits = DEFAULT_LIMITS.merge(limits).freeze
    @limits.each do |name, value|
      valid = name == :wall_seconds ? value.is_a?(Numeric) && value.positive? : value.is_a?(Integer) && value >= 0
      raise ArgumentError, "invalid workflow resource limit #{name}=#{value.inspect}" unless valid
    end
    @counts = Hash.new(0)
    @deadline = Process.clock_gettime(Process::CLOCK_MONOTONIC) + @limits.fetch(:wall_seconds)
    @cancelled = false
    @failure_message = nil
  end

  def consume(name, amount = 1)
    check!
    limit = @limits.fetch(name)
    unless amount.is_a?(Integer) && amount >= 0
      raise ArgumentError, "invalid workflow resource amount #{name}=#{amount.inspect}"
    end

    current = @counts.fetch(name, 0)
    exceed!(name) if amount > limit - current
    @counts[name] = current + amount
  end

  def observe(name, value)
    check!
    limit = @limits.fetch(name)
    unless value.is_a?(Integer) && value >= 0
      raise ArgumentError, "invalid workflow resource observation #{name}=#{value.inspect}"
    end

    exceed!(name) if value > limit
  end

  def remaining_seconds
    check!
    remaining = @deadline - Process.clock_gettime(Process::CLOCK_MONOTONIC)
    exceed!(:wall_seconds) unless remaining.positive?
    remaining
  end

  def within_deadline
    Timeout.timeout(remaining_seconds) { yield }
  rescue Timeout::Error
    exceed!(:wall_seconds)
  end

  def cancel!
    @cancelled = true
  end

  def check!
    raise Exceeded, @failure_message if @failure_message
    exceed!(:cancellation) if @cancelled
    exceed!(:wall_seconds) if Process.clock_gettime(Process::CLOCK_MONOTONIC) >= @deadline
  end

  def failed?
    !@failure_message.nil?
  end

  def count(name)
    @counts.fetch(name, 0)
  end

  def fail_closed(errors)
    errors.replace([@failure_message])
  end

  private

  def exceed!(name)
    limit = name == :cancellation ? 0 : @limits.fetch(name)
    @failure_message ||= "resource budget exceeded: #{LABELS.fetch(name)} (limit #{limit})"
    raise Exceeded, @failure_message
  end
end

# Run trusted Git with one shared resource budget. The process group contains
# Git's transport helpers too, so a deadline or quota failure cannot leave a
# remote helper running after the command is rejected.
class BoundedGitCommand
  MEMORY_BYTES = 256 * 1024 * 1024
  OPEN_FILES = 64
  WATCH_INTERVAL_SECONDS = 0.01

  class << self
    def run(environment, command, budget, watch: nil)
      budget.consume(:subprocesses)
      stdout_read, stdout_write = IO.pipe
      stderr_read, stderr_write = IO.pipe
      [stdout_read, stdout_write, stderr_read, stderr_write].each(&:binmode)
      pid = Process.spawn(
        environment,
        *command,
        unsetenv_others: true,
        out: stdout_write,
        err: stderr_write,
        **spawn_options(budget)
      )
      stdout_write.close
      stderr_write.close
      stdout = +"".b
      stderr = +"".b
      streams = { stdout_read => stdout, stderr_read => stderr }
      until streams.empty?
        check_live_limits(pid, budget, watch)
        timeout = [budget.remaining_seconds, WATCH_INTERVAL_SECONDS].min
        ready = IO.select(streams.keys, nil, nil, timeout)
        next unless ready

        ready.first.each do |stream|
          chunk = stream.read_nonblock(16 * 1024, exception: false)
          if chunk.nil?
            stream.close
            streams.delete(stream)
          elsif chunk != :wait_readable
            budget.consume(:git_output_bytes, chunk.bytesize)
            streams.fetch(stream) << chunk
          end
        end
      end
      status = wait_for_process(pid, budget, watch)
      waited = true
      watch&.call
      [stdout, stderr, status]
    ensure
      stdout_write&.close unless stdout_write&.closed?
      stderr_write&.close unless stderr_write&.closed?
      stdout_read&.close unless stdout_read&.closed?
      stderr_read&.close unless stderr_read&.closed?
      terminate_process_group(pid) if pid && !waited
    end

    def spawn_options(budget)
      file_limit = budget.limits.fetch(:git_store_file_bytes)
      options = {
        pgroup: true,
        rlimit_fsize: [file_limit, file_limit],
        rlimit_nofile: [OPEN_FILES, OPEN_FILES]
      }
      options[:rlimit_as] = [MEMORY_BYTES, MEMORY_BYTES] if RUBY_PLATFORM.include?("linux")
      options
    end

    def terminate_process_group(pid)
      signal_group("TERM", pid)
      20.times do
        result, = Process.wait2(pid, Process::WNOHANG)
        break if result

        IO.select(nil, nil, nil, 0.01)
      end
      signal_group("KILL", pid)
      Process.waitpid(pid)
    rescue Errno::ECHILD, Errno::ESRCH
      signal_group("KILL", pid)
    end

    private

    def wait_for_process(pid, budget, watch)
      loop do
        result, status = Process.wait2(pid, Process::WNOHANG)
        return status if result

        check_live_limits(pid, budget, watch)
        budget.check!
        IO.select(nil, nil, nil, [budget.remaining_seconds, WATCH_INTERVAL_SECONDS].min)
      end
    end

    def signal_group(signal, pid)
      Process.kill(signal, -pid)
    rescue Errno::ESRCH
      nil
    rescue Errno::EPERM
      begin
        Process.kill(signal, pid)
      rescue Errno::ESRCH
        nil
      end
    end

    def check_live_limits(pid, budget, watch)
      budget.observe(:git_processes, linux_descendant_count(pid))
      watch&.call
    end

    def linux_descendant_count(pid)
      return 1 unless File.directory?("/proc/#{pid}/task/#{pid}")

      count = 0
      pending = [pid]
      until pending.empty?
        begin
          current = pending.shift
          count += 1
          children_path = "/proc/#{current}/task/#{current}/children"
          children = File.open(children_path, "rb") { |file| file.read(4_097) }
          children = "".b if children.nil?
          raise "Git process tree metadata is too large" if children.bytesize > 4_096

          pending.concat(children.split.map { |child| Integer(child, 10) })
        rescue Errno::ENOENT
          next
        end
      end
      count
    end
  end
end

class RunCommandScanner
  Word = Struct.new(:parts, :raw, :unsafe_reasons, keyword_init: true) do
    def resolve(variables)
      value = +""
      parts.each do |kind, text|
        case kind
        when :literal
          value << text
        when :variable
          return unless variables.key?(text)

          value << variables.fetch(text)
        else
          return
        end
      end
      value
    end
  end

  Token = Struct.new(:kind, :value, keyword_init: true)

  DOWNLOAD_ERROR = "downloads a script or binary; vendor it or add explicit checksum validation to this checker"
  UNSAFE_ERROR = "cannot safely interpret run command"
  EXIT_SEMANTICS_ERROR = "approved workflow commands must run directly with unchanged exit semantics"
  SHELL_CONTROL_WORDS = %w[
    ! . alias and begin builtin case coproc do done elif else end esac eval fi
    for foreach function if in not or select source switch then time trap until
    while { }
  ].freeze
  STATIC_ASSIGNMENT_BUILTINS = %w[declare export local readonly typeset].freeze
  SHELL_EXECUTABLES = %w[
    ash bash bash.exe cmd cmd.exe csh dash elvish fish ksh mksh nu oil osh
    powershell powershell.exe pwsh pwsh.exe sh sh.exe tcsh xonsh yash zsh
  ].freeze
  UNSUPPORTED_SHELL_FORMS = %w[alias builtin case coproc for function select source trap unalias .].freeze
  UNSUPPORTED_COMMAND_RUNNERS = %w[
    autoload busybox chroot chrt doas enable find hash ionice nice numactl
    parallel runuser setsid stdbuf su systemd-run taskset timeout toybox watch xargs
  ].freeze
  # `run` is already a shell program. Trying to identify every program which can
  # start another program would just move the bypass to the next interpreter,
  # debugger, package runner, or extensible utility. Keep the executable policy
  # closed instead. These are the complete command lines used by this repository's
  # workflows; adding a new one requires an explicit security review here.
  APPROVED_WORKFLOW_COMMANDS = [
    %w[./scripts/check-github-actions.sh],
    %w[./scripts/check-rustsec.sh],
    %w[./scripts/run-rustsec-2024-0429-regression.sh],
    %w[./scripts/check-cargo-cache-size.sh],
    %w[./scripts/check-dco.sh],
    %w[python3 -I scripts/test-check-rustsec-2024-0429.py],
    %w[ruby scripts/test-check-github-actions.rb],
    %w[cargo fmt --all --check],
    %w[cargo clippy --workspace --all-targets -- -D warnings],
    %w[cargo install --locked cargo-deny@0.20.2],
    %w[cargo deny --locked --all-features --manifest-path Cargo.toml check -D warnings advisories licenses],
    %w[cargo deny --locked --all-features --manifest-path desktop/Cargo.toml check -D warnings advisories licenses],
    %w[cargo check --locked --workspace --all-targets --manifest-path desktop/Cargo.toml],
    %w[sudo apt-get update],
    %w[sudo apt-get install --yes --no-install-recommends libayatana-appindicator3-dev libgtk-3-dev librsvg2-dev libwebkit2gtk-4.1-dev libxdo-dev pkg-config],
    %w[cargo xtask codegen --check],
    %w[cargo test --workspace],
    %w[pnpm install --frozen-lockfile --filter @anastro/web],
    %w[pnpm install --frozen-lockfile --filter @anastro/agents],
    %w[pnpm install --frozen-lockfile --filter @anastro/op-sdk],
    ["pnpm", "install", "--frozen-lockfile", "--filter", "./sites/*"],
    %w[pnpm codegen],
    %w[pnpm typecheck],
    %w[pnpm test],
    %w[pnpm build],
    ["pnpm", "--filter", "./sites/*", "check"],
    ["pnpm", "--filter", "./sites/*", "build"],
    %w[git diff --exit-code src/api/cluster.d.ts],
    %w[git diff --exit-code ../api/openapi/agents.json src/anastrod/cluster.d.ts]
  ].map(&:freeze).freeze
  # The release workflow runs only these commands, and no other workflow may
  # run them. The scripts build, sign, and publish release images and build
  # the anastroctl binaries.
  RELEASE_WORKFLOW_COMMANDS = [
    %w[./scripts/release-runner-setup.sh],
    %w[./scripts/release-build.sh x86_64],
    %w[./scripts/release-build.sh aarch64],
    %w[./scripts/release-sign.sh x86_64],
    %w[./scripts/release-sign.sh aarch64],
    %w[./scripts/release-ctl.sh x86_64-unknown-linux-musl],
    %w[./scripts/release-ctl.sh aarch64-unknown-linux-musl],
    %w[./scripts/release-ctl.sh aarch64-apple-darwin],
    %w[./scripts/release-ctl.sh x86_64-apple-darwin],
    %w[./scripts/release-ctl-sign.sh],
    %w[./scripts/release-desktop.sh],
    %w[./scripts/release-desktop-sign.sh],
    %w[./scripts/release-publish.sh]
  ].map(&:freeze).freeze
  APPROVED_WORKFLOW_PROGRAMS = (
    APPROVED_WORKFLOW_COMMANDS.map { |command| command.map { |word| [:word, word].freeze }.freeze } +
    [
      [
        [:word, "pnpm"], [:word, "codegen"], [:operator, "&&"],
        [:word, "git"], [:word, "diff"], [:word, "--exit-code"],
        [:word, "src/api/cluster.d.ts"]
      ].map(&:freeze).freeze,
      [
        [:word, "pnpm"], [:word, "codegen"], [:operator, "&&"],
        [:word, "git"], [:word, "diff"], [:word, "--exit-code"],
        [:word, "../api/openapi/agents.json"], [:word, "src/anastrod/cluster.d.ts"]
      ].map(&:freeze).freeze
    ]
  ).freeze
  SUDO_SHORT_OPTIONS_WITH_ARGUMENTS = %w[C D R T U a c g h p r t u].freeze
  SUDO_SHORT_OPTIONS_WITHOUT_ARGUMENTS = %w[A B E H K P S b k n].freeze
  SUDO_LONG_OPTIONS_WITH_ARGUMENTS = %w[
    --chdir --chroot --close-from --command-timeout --group --host --other-user
    --prompt --role --type --user
  ].freeze
  SUDO_LONG_OPTIONS_WITHOUT_ARGUMENTS = %w[
    --askpass --background --bell --non-interactive --preserve-env
    --preserve-groups --remove-timestamp --reset-timestamp --set-home --stdin
  ].freeze
  SUDO_UNSAFE_MODES = %w[--edit --login --shell].freeze
  SUDO_TERMINAL_OPTIONS = %w[
    --help --list --validate --version
  ].freeze
  CONTAINER_EXECUTABLES = %w[docker podman].freeze
  CONTAINER_EXECUTABLE_ALIASES = %w[
    docker.exe podman.exe podman-remote podman-remote.exe
    docker-compose docker-compose.exe podman-compose podman-compose.exe
  ].freeze
  CONTAINER_GLOBAL_OPTIONS = {
    "docker" => {
      arguments: %w[-l --log-level],
      flags: %w[-D --debug],
      terminal: %w[-v --help --version]
    },
    "podman" => {
      arguments: %w[--log-level],
      flags: %w[--syslog],
      terminal: %w[-v --help --version]
    }
  }.freeze
  CONTAINER_IMAGE_OPTIONS = {
    arguments: %w[
      -a -u -w --arch --attach --authfile --creds --name --os --platform
      --pull --retry --retry-delay --user --variant --workdir
    ],
    flags: %w[
      -d -i -q -t --interactive --quiet --read-only --replace --rm
      --tls-verify --tty
    ],
    terminal: %w[--help]
  }.freeze
  CONTAINER_PULL_OPTIONS = {
    arguments: %w[
      --arch --os --platform --retry --retry-delay --variant
    ],
    flags: %w[-q --quiet --tls-verify],
    terminal: %w[--help]
  }.freeze
  DOCKER_SERVICE_OPTIONS = {
    arguments: %w[--image --name],
    flags: %w[
      -d -q -t --detach --force --quiet --read-only --tty --with-registry-auth
    ],
    terminal: %w[--help]
  }.freeze
  CONTAINER_MANIFEST_OPTIONS = {
    arguments: %w[--arch --os --variant],
    flags: %w[--all --amend --insecure --tls-verify --verbose],
    terminal: %w[--help]
  }.freeze
  COMPOSE_GLOBAL_OPTIONS = {
    arguments: %w[-f -p --file --project-name],
    flags: %w[--all-resources --compatibility --dry-run],
    terminal: %w[--help --version]
  }.freeze
  COMPOSE_FETCHING_COMMANDS = %w[build create pull run up watch].freeze
  INDIRECT_CONTAINER_COMMANDS = {
    "docker" => [
      %w[build], %w[builder build], %w[buildx bake], %w[buildx build],
      %w[image build], %w[image import], %w[import], %w[stack deploy]
    ],
    "podman" => [
      %w[auto-update], %w[build], %w[farm build], %w[image build],
      %w[image import], %w[import], %w[kube play], %w[play kube]
    ]
  }.freeze
  CONTAINER_GROUP_OPTIONS = {
    ["docker", "builder"] => { arguments: [], flags: [], terminal: %w[--help] },
    ["docker", "buildx"] => { arguments: %w[--builder --config], flags: %w[--debug], terminal: %w[--help] },
    ["docker", "image"] => { arguments: [], flags: [], terminal: %w[--help] },
    ["docker", "stack"] => { arguments: %w[--orchestrator], flags: [], terminal: %w[--help] },
    ["podman", "farm"] => { arguments: %w[--connection], flags: [], terminal: %w[--help] },
    ["podman", "image"] => { arguments: [], flags: [], terminal: %w[--help] },
    ["podman", "kube"] => { arguments: [], flags: [], terminal: %w[--help] },
    ["podman", "play"] => { arguments: [], flags: [], terminal: %w[--help] }
  }.freeze

  def initialize(digest_pattern, approved_container_images = [], approved_commands = APPROVED_WORKFLOW_COMMANDS)
    @digest_pattern = digest_pattern
    @approved_container_images = approved_container_images
    @approved_commands = approved_commands
  end

  # This is deliberately a conservative static policy, not a shell emulator.
  # It joins ordinary shell quote fragments, resolves simple literal assignments,
  # and understands command boundaries and common command prefixes. Syntax with
  # runtime command-forming semantics is rejected throughout the scalar instead
  # of being accepted based on whether its source happens to spell a blocked
  # executable or container subcommand.
  def scan(source)
    tokens, syntax_issues = lex(source)
    syntax_issues << "GitHub expression expansion is outside the static run-command policy" if source.include?("${{")
    findings = syntax_issues.each_with_object([]) do |reason, matches|
      matches << "#{UNSAFE_ERROR}: #{reason}"
    end

    if shell_exit_control?(tokens) && !approved_workflow_program?(tokens)
      findings << "#{UNSAFE_ERROR}: #{EXIT_SEMANTICS_ERROR}"
    end

    tokens.each do |token|
      next unless token.kind == :word

      token.value.unsafe_reasons.each do |reason|
        findings << "#{UNSAFE_ERROR}: #{reason}"
      end
    end

    variables = {}
    command = []
    tokens.each do |token|
      if token.kind == :operator
        analyze_command(command, variables, findings)
        command = []
      else
        command << token
      end
    end
    analyze_command(command, variables, findings)
    findings.uniq
  end

  private

  def lex(source)
    tokens = []
    issues = []
    index = 0

    while index < source.length
      case source[index]
      when " ", "\t", "\r"
        index += 1
      when "\n"
        tokens << Token.new(kind: :operator, value: "\n")
        index += 1
      when "#"
        index = source.index("\n", index) || source.length
      when "\\"
        if source[index + 1] == "\n" || source[index + 1, 2] == "\r\n"
          index += source[index + 1] == "\n" ? 2 : 3
        else
          word, index = read_word(source, index)
          tokens << Token.new(kind: :word, value: word)
        end
      else
        if operator_start?(source[index])
          operator, index = read_operator(source, index)
          kind = operator.start_with?("<", ">") ? :redirect : :operator
          tokens << Token.new(kind: kind, value: operator)
          issues << "here-documents and here-strings are outside the static run-command policy" if operator.start_with?("<<")
          issues << "parenthesized shell syntax is outside the static run-command policy" if %w[( )].include?(operator)
        elsif io_redirect_start?(source, index)
          operator, index = read_io_redirect(source, index)
          tokens << Token.new(kind: :redirect, value: operator)
          issues << "here-documents and here-strings are outside the static run-command policy" if operator.include?("<<")
        else
          word, index = read_word(source, index)
          tokens << Token.new(kind: :word, value: word)
        end
      end
    end

    [tokens, issues]
  end

  def operator_start?(character)
    ";&|()<>".include?(character)
  end

  def io_redirect_start?(source, index)
    return false unless source[index] =~ /[0-9]/

    end_index = index
    end_index += 1 while source[end_index] =~ /[0-9]/
    %w[< >].include?(source[end_index])
  end

  def read_operator(source, index)
    operators = %w[;;& <<< <<- && || ;; ;& >> << <> >& <& >| ; & | ( ) < >]
    operator = operators.find { |candidate| source[index, candidate.length] == candidate }
    [operator, index + operator.length]
  end

  def read_io_redirect(source, index)
    end_index = index
    end_index += 1 while source[end_index] =~ /[0-9]/
    operator, next_index = read_operator(source, end_index)
    [source[index...end_index] + operator, next_index]
  end

  def read_word(source, index)
    start = index
    parts = []
    unsafe_reasons = []

    while index < source.length && !word_boundary?(source[index])
      case source[index]
      when "'"
        closing = source.index("'", index + 1)
        unless closing
          append_literal(parts, source[(index + 1)..])
          unsafe_reasons << "unterminated single quote"
          index = source.length
          next
        end
        append_literal(parts, source[(index + 1)...closing])
        index = closing + 1
      when '"'
        index = read_double_quoted(source, index + 1, parts, unsafe_reasons)
      when "\\"
        if source[index + 1] == "\n" || source[index + 1, 2] == "\r\n"
          index += source[index + 1] == "\n" ? 2 : 3
        elsif index + 1 < source.length
          append_literal(parts, source[index + 1])
          index += 2
        else
          unsafe_reasons << "trailing backslash"
          index += 1
        end
      when "$"
        index = read_expansion(source, index, parts, unsafe_reasons)
      when "`"
        index = read_backticks(source, index, parts, unsafe_reasons)
      when "*", "?", "[", "{", "}"
        append_literal(parts, source[index])
        unsafe_reasons << "pathname or brace expansion is outside the static run-command policy"
        index += 1
      else
        append_literal(parts, source[index])
        index += 1
      end
    end

    append_literal(parts, "") if parts.empty?
    [Word.new(parts: parts, raw: source[start...index], unsafe_reasons: unsafe_reasons), index]
  end

  def read_double_quoted(source, index, parts, unsafe_reasons)
    while index < source.length
      case source[index]
      when '"'
        return index + 1
      when "\\"
        following = source[index + 1]
        if following == "\n" || source[index + 1, 2] == "\r\n"
          index += following == "\n" ? 2 : 3
        elsif %w[$ ` " \\].include?(following)
          append_literal(parts, following)
          index += 2
        else
          append_literal(parts, "\\")
          index += 1
        end
      when "$"
        index = read_expansion(source, index, parts, unsafe_reasons)
      when "`"
        index = read_backticks(source, index, parts, unsafe_reasons)
      else
        append_literal(parts, source[index])
        index += 1
      end
    end

    unsafe_reasons << "unterminated double quote"
    index
  end

  def read_expansion(source, index, parts, unsafe_reasons)
    following = source[index + 1]
    if following == "{"
      closing = source.index("}", index + 2)
      unless closing
        parts << [:dynamic, source[index..]]
        unsafe_reasons << "unterminated parameter expansion"
        return source.length
      end

      expression = source[(index + 2)...closing]
      if /\A[A-Za-z_][A-Za-z0-9_]*\z/.match?(expression)
        parts << [:variable, expression]
        unsafe_reasons << "parameter expansion is outside the static run-command policy"
      else
        parts << [:dynamic, source[index..closing]]
        unsafe_reasons << "parameter expansion with operators is outside the static run-command policy"
      end
      closing + 1
    elsif following == "("
      finish = consume_parenthesized(source, index + 1)
      parts << [:dynamic, source[index...finish]]
      unsafe_reasons << "command or arithmetic substitution"
      finish
    elsif following == "'" || following == '"'
      closing = source.index(following, index + 2)
      finish = closing ? closing + 1 : source.length
      parts << [:dynamic, source[index...finish]]
      unsafe_reasons << "ANSI-C or locale-translated quoting"
      finish
    elsif following && following =~ /[A-Za-z_]/
      finish = index + 2
      finish += 1 while source[finish] =~ /[A-Za-z0-9_]/
      parts << [:variable, source[(index + 1)...finish]]
      unsafe_reasons << "parameter expansion is outside the static run-command policy"
      finish
    else
      finish = [index + 2, source.length].min
      parts << [:dynamic, source[index...finish]]
      unsafe_reasons << "special parameter expansion is outside the static run-command policy"
      finish
    end
  end

  def read_backticks(source, index, parts, unsafe_reasons)
    closing = index + 1
    closing += 2 while closing < source.length && source[closing] == "\\" && closing + 1 < source.length
    closing += 1 while closing < source.length && source[closing] != "`"
    finish = closing < source.length ? closing + 1 : source.length
    parts << [:dynamic, source[index...finish]]
    unsafe_reasons << "backtick command substitution"
    finish
  end

  def consume_parenthesized(source, opening)
    depth = 0
    quote = nil
    escaped = false
    index = opening

    while index < source.length
      character = source[index]
      if escaped
        escaped = false
      elsif character == "\\"
        escaped = true
      elsif quote
        quote = nil if character == quote
      elsif character == "'" || character == '"'
        quote = character
      elsif character == "("
        depth += 1
      elsif character == ")"
        depth -= 1
        return index + 1 if depth.zero?
      end
      index += 1
    end
    source.length
  end

  def word_boundary?(character)
    character =~ /[\s;&|()<>]/
  end

  def append_literal(parts, text)
    if parts.last && parts.last.first == :literal
      parts.last[1] << text
    else
      parts << [:literal, +text]
    end
  end

  def shell_exit_control?(tokens)
    significant_tokens(tokens).any? do |token|
      token.kind == :operator ||
        (token.kind == :word && shell_control_word?(token.value))
    end
  end

  def shell_control_word?(word)
    raw = word.raw
    SHELL_CONTROL_WORDS.include?(raw) || /\A!+\z/.match?(raw)
  end

  def approved_workflow_program?(tokens)
    signature = significant_tokens(tokens).map do |token|
      return false unless %i[word operator].include?(token.kind)

      value = token.kind == :word ? token.value.resolve({}) : token.value
      if token.kind == :word
        return false unless value && token.value.unsafe_reasons.empty?
      end

      [token.kind, value]
    end
    APPROVED_WORKFLOW_PROGRAMS.include?(signature)
  end

  def significant_tokens(tokens)
    first = 0
    last = tokens.length
    first += 1 while first < last && layout_newline?(tokens[first])
    last -= 1 while last > first && layout_newline?(tokens[last - 1])
    tokens[first...last]
  end

  def layout_newline?(token)
    token.kind == :operator && token.value == "\n"
  end

  def analyze_command(tokens, variables, findings)
    analyze_redirections(tokens, findings)
    words = command_words(tokens)
    return if words.empty?

    values = words.map { |word| word.resolve(variables) }
    index = 0

    assignments = []
    while index < words.length && assignment?(values[index])
      assignments << values[index]
      index += 1
    end
    if index == words.length
      assignments.each do |assignment|
        name, value = assignment.split("=", 2)
        variables[name] = value
      end
      return
    end

    # Privileged setup is allowed only when the complete wrapper and payload
    # match one reviewed command. The ordinary wrapper path stays fail-closed.
    full_command = values[index..]
    return if assignments.empty? && @approved_commands.include?(full_command)

    unless assignments.empty?
      findings << "#{UNSAFE_ERROR}: command-scoped environment assignments are outside the static command policy"
    end

    direct_index = index
    index = unwrap_prefixes(words, values, index, findings)
    return unless index

    executable = values[index]
    unless executable
      findings << "#{UNSAFE_ERROR}: executable word is dynamic or malformed"
      return
    end

    executable_name = shell_basename(executable)
    if UNSUPPORTED_SHELL_FORMS.include?(executable_name) || UNSUPPORTED_COMMAND_RUNNERS.include?(executable_name)
      findings << "#{UNSAFE_ERROR}: #{executable_name} is outside the static command policy"
      return
    end

    if STATIC_ASSIGNMENT_BUILTINS.include?(executable)
      findings << "#{UNSAFE_ERROR}: #{executable} mutates the command environment"
      record_static_assignments(values, index + 1, variables)
      return
    end

    executable_name = shell_basename(executable)
    case executable_name
    when "curl", "wget"
      findings << DOWNLOAD_ERROR
    when *CONTAINER_EXECUTABLES
      if executable == executable_name
        analyze_container_command(executable, words, values, index + 1, findings)
      else
        findings << "#{UNSAFE_ERROR}: container executable #{executable.inspect} is not a trusted command identity"
      end
    when *CONTAINER_EXECUTABLE_ALIASES
      findings << "#{UNSAFE_ERROR}: container executable #{executable.inspect} is not a trusted command identity"
    when "eval"
      findings << "#{UNSAFE_ERROR}: eval constructs commands at runtime"
    when *SHELL_EXECUTABLES
      findings << "#{UNSAFE_ERROR}: shell execution from command text, a file, or standard input is outside the static command policy"
    when "sed"
      unless values[index..] == %w[sed -n 1p]
        findings << "#{UNSAFE_ERROR}: sed invocation is outside the static command policy"
      end
    else
      command = values[index..]
      direct = direct_index == index && assignments.empty?
      unless direct && @approved_commands.include?(command)
        findings << "#{UNSAFE_ERROR}: #{executable_name} invocation is outside the approved workflow command policy"
      end
    end
  end

  def analyze_redirections(tokens, findings)
    tokens.each do |token|
      next unless token.kind == :redirect

      findings << "#{UNSAFE_ERROR}: shell redirections are outside the approved workflow command policy (found #{token.value.inspect})"
    end
  end

  def command_words(tokens)
    words = []
    skip_redirect_target = false
    tokens.each do |token|
      if token.kind == :redirect
        skip_redirect_target = true
      elsif skip_redirect_target
        skip_redirect_target = false if token.kind == :word
      elsif token.kind == :word
        words << token.value
      end
    end
    words
  end

  def unwrap_prefixes(words, values, index, findings)
    loop do
      executable = values[index]
      return index unless executable

      case shell_basename(executable)
      when "env"
        index = skip_env_prefix(words, values, index + 1, findings)
      when "command"
        index = skip_command_prefix(values, index + 1, findings)
      when "sudo"
        index = skip_sudo_prefix(values, index + 1, findings)
      when "exec"
        index = skip_exec_prefix(values, index + 1, findings)
      when "nohup"
        index = skip_nohup_prefix(values, index + 1, findings)
      when "time"
        index = skip_time_prefix(values, index + 1, findings)
      else
        return index
      end

      return unless index && index < words.length
      index += 1 while assignment?(values[index])
    end
  end

  def skip_env_prefix(words, values, index, findings)
    while index < words.length
      value = values[index]
      return reject_wrapper(findings, "env", "has a dynamic or malformed option") unless value
      return index + 1 if value == "--"
      return index + 1 if value == "-"
      if value == "-S" || value.start_with?("-S") || value == "--split-string"
        findings << "#{UNSAFE_ERROR}: env split-string constructs arguments at runtime"
        return
      end
      if value.start_with?("--split-string=")
        findings << "#{UNSAFE_ERROR}: env split-string constructs arguments at runtime"
        return
      elsif %w[--ignore-environment --null --debug].include?(value)
        index += 1
      elsif %w[--unset --chdir --argv0].include?(value)
        index = require_option_argument(values, index, "env", value, findings)
      elsif /\A--(?:unset|chdir|argv0)=/.match?(value)
        index += 1
      elsif value.start_with?("--")
        return reject_wrapper(findings, "env", "uses unsupported option #{value.inspect}")
      elsif value.start_with?("-")
        index = skip_env_short_options(values, index, findings)
      elsif assignment?(value)
        findings << "#{UNSAFE_ERROR}: env assignments can change command execution"
        index += 1
      else
        return index
      end
      return unless index
    end
    index
  end

  def skip_env_short_options(values, index, findings)
    option = values[index]
    characters = option[1..]
    return index if characters.empty?

    characters.each_char.with_index do |character, offset|
      if %w[i 0 v].include?(character)
        next
      elsif %w[u C a].include?(character)
        return index + 1 if offset + 1 < characters.length

        return require_option_argument(values, index, "env", "-#{character}", findings)
      else
        return reject_wrapper(findings, "env", "uses unsupported option -#{character}")
      end
    end
    index + 1
  end

  def skip_command_prefix(values, index, findings)
    inspection = false
    while index < values.length
      value = values[index]
      return reject_wrapper(findings, "command", "has a dynamic or malformed option") unless value
      return inspection ? nil : index + 1 if value == "--"
      return inspection ? nil : index unless value.start_with?("-") && value != "-"

      value[1..].each_char do |character|
        unless %w[p v V].include?(character)
          return reject_wrapper(findings, "command", "uses unsupported option -#{character}")
        end
        inspection = true if %w[v V].include?(character)
      end
      index += 1
    end
    index
  end

  def skip_sudo_prefix(values, index, findings)
    while index < values.length
      value = values[index]
      return reject_wrapper(findings, "sudo", "has a dynamic or malformed option") unless value
      return index + 1 if value == "--"
      return index unless value.start_with?("-") && value != "-"

      if value.start_with?("--")
        name = value.split("=", 2).first
        if SUDO_UNSAFE_MODES.include?(name)
          return reject_wrapper(findings, "sudo", "mode #{name} invokes or selects commands outside the static policy")
        end
        return if SUDO_TERMINAL_OPTIONS.include?(name)
        if SUDO_LONG_OPTIONS_WITH_ARGUMENTS.include?(name)
          index = value.include?("=") ? index + 1 : require_option_argument(values, index, "sudo", name, findings)
        elsif SUDO_LONG_OPTIONS_WITHOUT_ARGUMENTS.include?(name) || value.start_with?("--preserve-env=")
          index += 1
        else
          return reject_wrapper(findings, "sudo", "uses unsupported option #{value.inspect}")
        end
      else
        index = skip_sudo_short_options(values, index, findings)
      end
      return unless index
    end
    index
  end

  def skip_sudo_short_options(values, index, findings)
    option = values[index]
    characters = option[1..]
    return index if characters.empty?

    characters.each_char.with_index do |character, offset|
      if %w[e i s].include?(character)
        return reject_wrapper(findings, "sudo", "mode -#{character} invokes or selects commands outside the static policy")
      end
      return if %w[l V v].include?(character)
      if SUDO_SHORT_OPTIONS_WITHOUT_ARGUMENTS.include?(character)
        next
      elsif SUDO_SHORT_OPTIONS_WITH_ARGUMENTS.include?(character)
        return index + 1 if offset + 1 < characters.length

        return require_option_argument(values, index, "sudo", "-#{character}", findings)
      else
        return reject_wrapper(findings, "sudo", "uses unsupported option -#{character}")
      end
    end
    index + 1
  end

  def skip_exec_prefix(values, index, findings)
    while index < values.length
      value = values[index]
      return reject_wrapper(findings, "exec", "has a dynamic or malformed option") unless value
      return index + 1 if value == "--"
      return index unless value.start_with?("-") && value != "-"

      characters = value[1..]
      characters.each_char.with_index do |character, offset|
        if %w[c l].include?(character)
          next
        elsif character == "a"
          return index + 1 if offset + 1 < characters.length

          return require_option_argument(values, index, "exec", "-a", findings)
        else
          return reject_wrapper(findings, "exec", "uses unsupported option -#{character}")
        end
      end
      index += 1
    end
    index
  end

  def skip_nohup_prefix(values, index, findings)
    value = values[index]
    return index unless value
    return index + 1 if value == "--"
    return if %w[--help --version].include?(value)
    return index unless value.start_with?("-") && value != "-"

    reject_wrapper(findings, "nohup", "uses unsupported option #{value.inspect}")
  end

  def skip_time_prefix(values, index, findings)
    while index < values.length
      value = values[index]
      return reject_wrapper(findings, "time", "has a dynamic or malformed option") unless value
      return index + 1 if value == "--"
      return index unless value.start_with?("-") && value != "-"

      if value.start_with?("--")
        name = value.split("=", 2).first
        return if %w[--help --version].include?(name)
        if %w[--output --format].include?(name)
          index = value.include?("=") ? index + 1 : require_option_argument(values, index, "time", name, findings)
        elsif %w[--append --portability --quiet --verbose].include?(name)
          index += 1
        else
          return reject_wrapper(findings, "time", "uses unsupported option #{value.inspect}")
        end
      else
        index = skip_time_short_options(values, index, findings)
      end
      return unless index
    end
    index
  end

  def skip_time_short_options(values, index, findings)
    option = values[index]
    characters = option[1..]
    return index if characters.empty?

    characters.each_char.with_index do |character, offset|
      return if character == "V"
      if %w[a p q v].include?(character)
        next
      elsif %w[f o].include?(character)
        return index + 1 if offset + 1 < characters.length

        return require_option_argument(values, index, "time", "-#{character}", findings)
      else
        return reject_wrapper(findings, "time", "uses unsupported option -#{character}")
      end
    end
    index + 1
  end

  def require_option_argument(values, index, wrapper, option, findings)
    if index + 1 >= values.length
      return reject_wrapper(findings, wrapper, "option #{option} is missing its argument")
    end
    index + 2
  end

  def reject_wrapper(findings, wrapper, reason)
    findings << "#{UNSAFE_ERROR}: #{wrapper} #{reason}"
    nil
  end

  def skip_container_options(words, values, index, policy, command, findings)
    while index < values.length
      value = values[index]
      unless value
        return index unless words[index]&.raw&.start_with?("-")

        findings << "#{UNSAFE_ERROR}: #{command} has a dynamic or malformed option"
        return
      end
      return index + 1 if value == "--"
      return index unless value.start_with?("-") && value != "-"

      if value.start_with?("--")
        name = value.split("=", 2).first
        return if policy.fetch(:terminal, []).include?(name)

        if policy.fetch(:arguments).include?(name)
          if value.include?("=")
            index += 1
          elsif index + 1 < values.length && values[index + 1]
            index += 2
          else
            display = words[index]&.raw || value
            findings << "#{UNSAFE_ERROR}: #{command} option #{display.inspect} is missing a static argument"
            return
          end
        elsif policy.fetch(:flags).include?(name)
          index += 1
        else
          findings << "#{UNSAFE_ERROR}: #{command} uses unsupported option #{value.inspect}"
          return
        end
      else
        next_index = skip_container_short_options(words, values, index, policy, command, findings)
        return unless next_index

        index = next_index
      end
    end
    index
  end

  def skip_container_short_options(words, values, index, policy, command, findings)
    value = values[index]
    return if policy.fetch(:terminal, []).include?(value)

    value[1..].each_char.with_index do |character, offset|
      option = "-#{character}"
      if policy.fetch(:flags).include?(option)
        next
      elsif policy.fetch(:arguments).include?(option)
        return index + 1 if offset + 2 < value.length
        return index + 2 if index + 1 < values.length && values[index + 1]

        display = words[index]&.raw || value
        findings << "#{UNSAFE_ERROR}: #{command} option #{display.inspect} is missing a static argument"
        return
      else
        findings << "#{UNSAFE_ERROR}: #{command} uses unsupported option #{option.inspect}"
        return
      end
    end
    index + 1
  end

  def analyze_container_command(executable, words, values, index, findings)
    cli = executable
    index = skip_container_options(words, values, index, CONTAINER_GLOBAL_OPTIONS.fetch(cli), cli, findings)
    return unless index

    if values[index] == "compose"
      analyze_compose_command(cli, words, values, index + 1, findings)
      return
    end

    command_index = index
    command = values[index]
    unless command
      findings << "#{UNSAFE_ERROR}: #{cli} subcommand is dynamic or missing"
      return
    end

    path = [command]
    if %w[container image].include?(command)
      path << values[index + 1]
      index += 1
    end

    if path == %w[pull] || path == %w[image pull]
      analyze_container_image_operand(cli, path, words, values, index + 1, findings, pull: true)
    elsif [%w[run], %w[create], %w[container run], %w[container create]].include?(path)
      analyze_container_image_operand(cli, path, words, values, index + 1, findings)
    elsif cli == "docker" && command == "service"
      analyze_docker_service(words, values, command_index + 1, findings)
    elsif command == "manifest"
      analyze_container_manifest(cli, words, values, command_index + 1, findings)
    elsif (indirect_path = indirect_container_path(cli, words, values, command_index, findings))
      display = indirect_path.join(" ")
      findings << "#{cli} #{display} may resolve images from external input; the workflow policy cannot verify immutable digests"
    else
      display = path.compact.join(" ")
      findings << "#{UNSAFE_ERROR}: #{cli} subcommand #{display.inspect} is outside the approved container command policy"
    end
  end

  def analyze_container_image_operand(cli, path, words, values, index, findings, pull: false)
    command = "#{cli} #{path.join(" ")}"
    policy = pull ? CONTAINER_PULL_OPTIONS : CONTAINER_IMAGE_OPTIONS
    index = skip_container_options(words, values, index, policy, command, findings)
    return unless index

    if pull
      images = values[index..].to_a
      invalid_offset = images.index { |image| !image || !@digest_pattern.match?(image) }
      if !images.empty? && !invalid_offset
        images.each do |image|
          unless @approved_container_images.include?(image)
            findings << "container image is not approved: #{image}"
          end
        end
        return
      end

      invalid_index = index + (invalid_offset || 0)
      display = values[invalid_index] || words[invalid_index]&.raw || "<dynamic or missing image>"
      findings << "pulls a container image without an immutable sha256 digest: #{display}"
      if invalid_offset&.positive?
        findings << "#{UNSAFE_ERROR}: #{command} has unsupported trailing image operands"
      end
      return
    end

    image = values[index]
    unless image && @digest_pattern.match?(image)
      display = image || words[index]&.raw || "<dynamic or missing image>"
      findings << "container operation may fetch an image without an immutable sha256 digest: #{display}"
    else
      findings << "container image is not approved: #{image}" unless @approved_container_images.include?(image)
    end

    return unless index + 1 < values.length

    payload = words[(index + 1)..].map(&:raw).join(" ")
    findings << "#{UNSAFE_ERROR}: #{command} payload #{payload.inspect} is outside the approved container command policy"
  end

  def analyze_compose_command(cli, words, values, index, findings)
    command = "#{cli} compose"
    index = skip_container_options(words, values, index, COMPOSE_GLOBAL_OPTIONS, command, findings)
    return unless index

    subcommand = values[index]
    unless subcommand
      findings << "#{UNSAFE_ERROR}: #{command} subcommand is dynamic or missing"
      return
    end
    unless COMPOSE_FETCHING_COMMANDS.include?(subcommand)
      findings << "#{UNSAFE_ERROR}: #{command} subcommand #{subcommand.inspect} is outside the approved container command policy"
      return
    end

    findings << "#{command} #{subcommand} may resolve images from external configuration; the workflow policy cannot verify immutable digests"
  end

  def analyze_docker_service(words, values, index, findings)
    group_policy = { arguments: [], flags: [], terminal: %w[--help] }
    index = skip_container_options(words, values, index, group_policy, "docker service", findings)
    return unless index

    subcommand = values[index]
    unless %w[create update].include?(subcommand)
      display = subcommand || "<dynamic or missing subcommand>"
      findings << "#{UNSAFE_ERROR}: docker service subcommand #{display.inspect} is outside the approved container command policy"
      return
    end

    options_start = index + 1
    operand_index = skip_container_options(
      words, values, options_start, DOCKER_SERVICE_OPTIONS, "docker service #{subcommand}", findings
    )
    return unless operand_index

    if subcommand == "create"
      validate_container_image(values[operand_index], words[operand_index], findings)
      if operand_index + 1 < values.length
        payload = words[(operand_index + 1)..].map(&:raw).join(" ")
        findings << "#{UNSAFE_ERROR}: docker service create payload #{payload.inspect} is outside the approved container command policy"
      end
      return
    end

    image = nil
    image_word = nil
    (options_start...operand_index).each do |option_index|
      value = values[option_index]
      if value&.start_with?("--image=")
        image = value.split("=", 2).last
        image_word = words[option_index]
      elsif value == "--image"
        image = values[option_index + 1]
        image_word = words[option_index + 1]
      end
    end
    validate_container_image(image, image_word, findings) if image || image_word
  end

  def analyze_container_manifest(cli, words, values, index, findings)
    group_policy = { arguments: [], flags: [], terminal: %w[--help] }
    index = skip_container_options(words, values, index, group_policy, "#{cli} manifest", findings)
    return unless index

    subcommand = values[index]
    unless %w[add create inspect].include?(subcommand)
      display = subcommand || "<dynamic or missing subcommand>"
      findings << "#{UNSAFE_ERROR}: #{cli} manifest subcommand #{display.inspect} is outside the approved container command policy"
      return
    end

    operand_index = skip_container_options(
      words, values, index + 1, CONTAINER_MANIFEST_OPTIONS, "#{cli} manifest #{subcommand}", findings
    )
    return unless operand_index

    if subcommand == "inspect"
      validate_container_image(values[operand_index], words[operand_index], findings)
      return
    end

    # create and add name a local destination first, followed by registry
    # images whose manifests the CLI resolves.
    ((operand_index + 1)...values.length).each do |image_index|
      validate_container_image(values[image_index], words[image_index], findings)
    end
  end

  def validate_container_image(image, word, findings)
    if image && @digest_pattern.match?(image)
      findings << "container image is not approved: #{image}" unless @approved_container_images.include?(image)
      return
    end

    display = image || word&.raw || "<dynamic or missing image>"
    findings << "container operation may fetch an image without an immutable sha256 digest: #{display}"
  end

  def indirect_container_path(cli, words, values, index, findings)
    candidates = INDIRECT_CONTAINER_COMMANDS.fetch(cli)
    direct = candidates.find { |candidate| candidate.length == 1 && values[index] == candidate.first }
    return direct if direct

    group = values[index]
    policy = CONTAINER_GROUP_OPTIONS[[cli, group]]
    return unless policy

    subcommand_index = skip_container_options(words, values, index + 1, policy, "#{cli} #{group}", findings)
    return unless subcommand_index

    candidates.find do |candidate|
      candidate.length == 2 && candidate.first == group && candidate.last == values[subcommand_index]
    end
  end

  def assignment?(value)
    value && /\A[A-Za-z_][A-Za-z0-9_]*=/.match?(value)
  end

  def record_static_assignments(values, index, variables)
    index += 1 while values[index]&.start_with?("-")
    values[index..].to_a.each do |assignment|
      next unless assignment?(assignment)

      name, value = assignment.split("=", 2)
      variables[name] = value
    end
  end

  def shell_basename(value)
    value.split("/").last
  end

end

class WorkflowSecurityChecker
  # Fork pull requests run `pull_request` workflows with a read-only token, no
  # secrets, and caches scoped to the pull request, so CI may run on them.
  # `pull_request_target` and every other event stay rejected.
  MAIN_BRANCH_FILTER = { "branches" => ["main"].freeze }.freeze
  TRIGGER_POLICIES = [
    { "push" => MAIN_BRANCH_FILTER }.freeze,
    { "push" => MAIN_BRANCH_FILTER, "pull_request" => MAIN_BRANCH_FILTER }.freeze
  ].freeze
  # release.yml runs only for pushed v* tags. A tag ruleset limits who can push
  # them, and the release environment's required reviewer gates the jobs that
  # receive secrets. No other workflow may use this trigger.
  RELEASE_WORKFLOW = ".github/workflows/release.yml"
  RELEASE_TRIGGER_POLICY = { "push" => { "tags" => ["v*"].freeze }.freeze }.freeze
  YAML_EXTENSIONS = %w[.yaml .yml].freeze
  MAX_SOURCE_BYTES = 1024 * 1024
  MAX_AST_NODES = 10_000
  MAX_SCALAR_BYTES = 128 * 1024
  MAX_NESTING = 100
  MAX_CHECKED_YAML_FILES = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:yaml_files)
  MAX_CANDIDATE_BYTES = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:candidate_bytes)
  MAX_DIRECTORIES = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:directories)
  MAX_FILESYSTEM_ENTRIES = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:filesystem_entries)
  MAX_TRAVERSAL_DEPTH = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:traversal_depth)
  MAX_YAML_DOCUMENTS = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:yaml_documents)
  MAX_YAML_ALIASES = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:yaml_aliases)
  MAX_TOTAL_AST_NODES = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:ast_nodes)
  MAX_TOTAL_SCALAR_BYTES = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:scalar_bytes)
  MAX_ERRORS = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:errors)
  MAX_LOCAL_ACTION_REFERENCES = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:local_action_references)
  MAX_RECURSIVE_MANIFESTS = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:recursive_manifests)
  MAX_RECURSIVE_DEPTH = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:recursive_depth)
  MAX_GIT_OBJECT_READS = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:git_object_reads)
  MAX_GIT_OBJECT_BYTES = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:git_object_bytes)
  MAX_GIT_SUBPROCESSES = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:subprocesses)
  MAX_WALL_SECONDS = WorkflowResourceBudget::DEFAULT_LIMITS.fetch(:wall_seconds)
  SHA_40 = /\A[0-9a-fA-F]{40}\z/
  SHA_256_IMAGE = /@sha256:[0-9a-fA-F]{64}\z/
  EXACT_VERSION = /\A[0-9]+\.[0-9]+\.[0-9]+\z/
  # The comment names the upstream ref represented by the pinned SHA. Accept
  # exact SemVer-style tags and conventional default branches, not prose.
  ACTION_VERSION_ANNOTATION = /\A(?:v?[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?|main|master)\z/
  BLOCK_SCALAR_STYLES = [Psych::Nodes::Scalar::LITERAL, Psych::Nodes::Scalar::FOLDED].freeze
  ACTION_RUNTIME_SCALAR_STYLES = [
    Psych::Nodes::Scalar::PLAIN,
    Psych::Nodes::Scalar::SINGLE_QUOTED,
    Psych::Nodes::Scalar::DOUBLE_QUOTED
  ].freeze
  GITHUB_OWNER = /\A[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?\z/
  GITHUB_REPOSITORY = /\A[A-Za-z0-9_.-]+\z/
  REMOTE_ACTION = /\A([^\/@\s]+)\/([^\/@\s]+)((?:\/[^\/@\s]+)*)@([^@\s]+)\z/
  ACTION_PATH_SEGMENT = /\A[A-Za-z0-9_.-]+\z/
  WINDOWS_RESERVED_PATH_SEGMENT = /\A(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|\z)/i
  # actions/runner@8cfa1049f86781d141056082d73802d56cd2b433
  # ActionManifestManager.Load switches directly on these string values. The
  # root properties are exact lowercase names; only selected nested metadata
  # fields use OrdinalIgnoreCase.
  ACTION_MANIFEST_ROOT_PROPERTIES = %w[name description inputs outputs runs].freeze
  SUPPORTED_LOCAL_ACTION_RUNTIMES = %w[docker composite node12 node16 node20 node24].freeze
  ActionInputPolicy = Struct.new(:literal_values, :expression_values, :optional, keyword_init: true)
  # `workflows` limits an action to the listed workflow files; nil allows it
  # in every workflow.
  ActionPolicy = Struct.new(:sha, :annotation, :step_keys, :inputs, :workflows, keyword_init: true)
  LocalActionPolicy = Struct.new(:step_keys, :inputs, :job_environments, keyword_init: true)
  RUST_TOOLCHAIN_VERSION = "1.100.0"
  RUSTUP_TOOLCHAIN_OVERRIDE_NAMES = %w[rust-toolchain rust-toolchain.toml].freeze
  TRUSTED_RUST_TOOLCHAIN_TOML = <<~TOML.freeze
    [toolchain]
    channel = "#{RUST_TOOLCHAIN_VERSION}"
    components = ["rustfmt", "clippy"]
    targets = ["aarch64-unknown-linux-musl"]
  TOML
  APPROVED_ACTIONS = {
    "actions/checkout" => ActionPolicy.new(
      sha: "11d5960a326750d5838078e36cf38b85af677262",
      annotation: "v4.4.0",
      step_keys: %w[uses with].freeze,
      inputs: {
        "persist-credentials" => ActionInputPolicy.new(
          literal_values: ["false"].freeze,
          expression_values: [].freeze
        ).freeze,
        "fetch-depth" => ActionInputPolicy.new(
          literal_values: ["0"].freeze,
          expression_values: [].freeze,
          optional: true
        ).freeze
      }.freeze
    ).freeze,
    "dtolnay/rust-toolchain" => ActionPolicy.new(
      sha: "683b588c487a69d01f6c6ddf40f036ff682cc2c8",
      annotation: "master",
      step_keys: %w[uses with].freeze,
      inputs: {
        "toolchain" => ActionInputPolicy.new(
          literal_values: [RUST_TOOLCHAIN_VERSION].freeze,
          expression_values: [].freeze
        ).freeze,
        "components" => ActionInputPolicy.new(
          literal_values: ["rustfmt, clippy"].freeze,
          expression_values: [].freeze
        ).freeze
      }.freeze
    ).freeze,
    "pnpm/action-setup" => ActionPolicy.new(
      sha: "b906affcce14559ad1aafd4ab0e942779e9f58b1",
      annotation: "v4.3.0",
      step_keys: %w[uses with].freeze,
      inputs: {
        "version" => ActionInputPolicy.new(
          literal_values: ["12.9.0"].freeze,
          expression_values: [].freeze
        ).freeze
      }.freeze
    ).freeze,
    "actions/setup-node" => ActionPolicy.new(
      sha: "49933ea5288caeca8642d1e84afbd3f7d6820020",
      annotation: "v4.4.0",
      step_keys: %w[uses with].freeze,
      inputs: {
        "node-version" => ActionInputPolicy.new(
          literal_values: ["24.22.3"].freeze,
          expression_values: [].freeze
        ).freeze,
        "cache" => ActionInputPolicy.new(
          literal_values: ["pnpm"].freeze,
          expression_values: [].freeze
        ).freeze
      }.freeze
    ).freeze,
    "cachix/install-nix-action" => ActionPolicy.new(
      sha: "382a9ed9481c7c1f94f68b72ef105b3417c73877",
      annotation: "v32.1.0",
      step_keys: %w[uses].freeze,
      inputs: {}.freeze,
      workflows: [RELEASE_WORKFLOW].freeze
    ).freeze,
    "actions/upload-artifact" => ActionPolicy.new(
      sha: "cf430e030ddbb5b0abf93d22962f4752f3646cd9",
      annotation: "v7.0.2",
      step_keys: %w[uses with].freeze,
      inputs: {
        "name" => ActionInputPolicy.new(
          literal_values: %w[image-x86_64 image-aarch64 ctl-x86_64-linux ctl-aarch64-linux ctl-macos desktop-macos].freeze,
          expression_values: [].freeze
        ).freeze,
        "path" => ActionInputPolicy.new(
          literal_values: ["dist/"].freeze,
          expression_values: [].freeze
        ).freeze,
        "if-no-files-found" => ActionInputPolicy.new(
          literal_values: ["error"].freeze,
          expression_values: [].freeze
        ).freeze
      }.freeze,
      workflows: [RELEASE_WORKFLOW].freeze
    ).freeze,
    "actions/download-artifact" => ActionPolicy.new(
      sha: "9000827ccba6bdab643e8b6fd33ac0654aef8333",
      annotation: "v8.0.2",
      step_keys: %w[uses with].freeze,
      inputs: {
        "path" => ActionInputPolicy.new(
          literal_values: ["dist"].freeze,
          expression_values: [].freeze
        ).freeze,
        "merge-multiple" => ActionInputPolicy.new(
          literal_values: ["true"].freeze,
          expression_values: [].freeze
        ).freeze
      }.freeze,
      workflows: [RELEASE_WORKFLOW].freeze
    ).freeze,
    "actions/attest-build-provenance" => ActionPolicy.new(
      sha: "4d101475d8b20a2381f78447822ac1eab6504dd8",
      annotation: "v4.2.2",
      step_keys: %w[uses with].freeze,
      inputs: {
        "subject-path" => ActionInputPolicy.new(
          literal_values: ["dist/*"].freeze,
          expression_values: [].freeze
        ).freeze
      }.freeze,
      workflows: [RELEASE_WORKFLOW].freeze
    ).freeze
  }.freeze
  # Local actions execute code from this repository with the caller's runner
  # context. Approve each path separately, including its exact step keys,
  # input names and values, and any environment-bound job names. An empty map
  # is intentional while the committed workflows use no local actions.
  APPROVED_LOCAL_ACTIONS = {}.freeze
  # Workflow containers and image-fetching run commands remain disabled. The
  # PostgreSQL image below is accepted only in the exact CI service policy, so
  # approving it does not permit `docker run` or a job container.
  APPROVED_CONTAINER_IMAGES = [].freeze
  APPROVED_DOCKER_ACTIONS = {}.freeze
  POSTGRES_SERVICE_IMAGE = "postgres:17.6-bookworm@sha256:f3bd19c606e442c3d7bdfa8002e03fe260a1023351e0ea4598032022b68dd6e3"
  POSTGRES_ADMIN_PASSWORD = "anastro-ci-admin-only"
  POSTGRES_TEST_PASSWORD = "anastro-ci-test-only"
  POSTGRES_DATABASE_URL = "postgresql://anastro_ci:#{POSTGRES_TEST_PASSWORD}@127.0.0.1:5432/postgres"
  POSTGRES_SERVICE_POLICY = {
    "image" => POSTGRES_SERVICE_IMAGE,
    "env" => {
      "POSTGRES_DB" => "postgres",
      "POSTGRES_USER" => "anastro_admin",
      "POSTGRES_PASSWORD" => POSTGRES_ADMIN_PASSWORD
    }.freeze,
    "ports" => ["127.0.0.1:5432:5432"].freeze,
    "options" => '--health-cmd "pg_isready --username anastro_admin --dbname postgres" --health-interval 5s --health-timeout 5s --health-retries 12 --health-start-period 5s'
  }.freeze
  POSTGRES_BOOTSTRAP_COMMAND = "psql --host=127.0.0.1 --port=5432 --username=anastro_admin --dbname=postgres --set=ON_ERROR_STOP=1 --command=\"CREATE ROLE anastro_ci LOGIN CREATEDB PASSWORD '#{POSTGRES_TEST_PASSWORD}'; GRANT CREATE ON DATABASE postgres TO anastro_ci; GRANT SET ON PARAMETER anastro.migrations TO anastro_ci\""
  POSTGRES_BOOTSTRAP_STEP_POLICY = {
    "name" => "Create SQLx test role",
    "run" => POSTGRES_BOOTSTRAP_COMMAND,
    "env" => { "PGPASSWORD" => POSTGRES_ADMIN_PASSWORD }.freeze
  }.freeze
  POSTGRES_TEST_STEP_POLICY = {
    "run" => "cargo test --workspace",
    "env" => { "DATABASE_URL" => POSTGRES_DATABASE_URL }.freeze
  }.freeze
  RUNTIME_VERSION_RULES = {
    "actions/setup-node" => ["node-version", "setup-node runtime"],
    "dtolnay/rust-toolchain" => ["toolchain", "Rust toolchain"]
  }.freeze
  APPROVED_RUNNER_OS = {
    "ubuntu-latest" => "linux",
    "ubuntu-24.04" => "linux",
    "macos-latest" => "macos",
    "windows-latest" => "windows"
  }.freeze
  # Reusable workflows run outside the ordinary job runner policy. Keep the
  # production allowlist empty until a concrete workflow, commit, and complete
  # caller input set have been reviewed together.
  APPROVED_REUSABLE_WORKFLOWS = {}.freeze
  REUSABLE_WORKFLOW_JOB_KEYS = %w[
    concurrency if name needs permissions secrets strategy uses with
  ].freeze
  REUSABLE_WORKFLOW_PATH = /\A\.github\/workflows\/[A-Za-z0-9_.-]+\.ya?ml\z/
  REUSABLE_ONLY_JOB_KEYS = %w[secrets uses with].freeze
  # A run step inherits workflow, job, and step env entries. Keep the allowed
  # values exact so profile settings cannot turn into compiler or linker hooks.
  APPROVED_RUN_ENVIRONMENT = {
    "CARGO_PROFILE_DEV_DEBUG" => ["0"].freeze,
    "CARGO_PROFILE_TEST_DEBUG" => ["0"].freeze,
    "CARGO_INCREMENTAL" => ["0"].freeze,
    "RUSTUP_TOOLCHAIN" => [RUST_TOOLCHAIN_VERSION].freeze
  }.freeze
  # These are repository directories used by the live workflows. Each entry is
  # also required to be a directory in the pinned commit, so a symlink cannot
  # redirect a run step outside GITHUB_WORKSPACE.
  APPROVED_WORKING_DIRECTORIES = %w[. agents op-sdk web].freeze
  ENVIRONMENT_NAME = /\A[A-Za-z_][A-Za-z0-9_]*\z/
  TOP_LEVEL_PERMISSIONS = { "contents" => "read" }.freeze
  PERMISSION_LEVELS = { "none" => 0, "read" => 1, "write" => 2 }.freeze
  # Secrets and github.token reach a workflow only through the exact release
  # step policies below. Any other expression naming a credential fails.
  CREDENTIAL_EXPRESSION = /secrets|token/i
  RELEASE_ENVIRONMENT = "release"
  RELEASE_IMAGE_JOBS = {
    "image-x86_64" => { arch: "x86_64", runner: "ubuntu-24.04" }.freeze,
    "image-aarch64" => { arch: "aarch64", runner: "ubuntu-24.04-arm" }.freeze
  }.freeze
  # The anastroctl jobs hold no write permissions. Only ctl-macos binds to the
  # release environment, for the Developer ID signing step. desktop-macos
  # builds the desktop app and signs it the same way.
  RELEASE_CTL_JOBS = {
    "ctl-x86_64-linux" => { runner: "ubuntu-24.04", targets: %w[x86_64-unknown-linux-musl].freeze }.freeze,
    "ctl-aarch64-linux" => { runner: "ubuntu-24.04-arm", targets: %w[aarch64-unknown-linux-musl].freeze }.freeze,
    "ctl-macos" => { runner: "macos-15", targets: %w[aarch64-apple-darwin x86_64-apple-darwin].freeze }.freeze
  }.freeze
  RELEASE_ONLY_RUNNER_OS = { "ubuntu-24.04-arm" => "linux", "macos-15" => "macos" }.freeze
  RELEASE_PUBLISH_JOB = "publish"
  RELEASE_PUBLISH_PERMISSIONS = {
    "contents" => "write",
    "id-token" => "write",
    "attestations" => "write"
  }.freeze
  RELEASE_SIGNING_ENVIRONMENT = {
    "SECUREBOOT_DB_KEY" => "${{ secrets.SECUREBOOT_DB_KEY }}",
    "SECUREBOOT_PCR_KEY" => "${{ secrets.SECUREBOOT_PCR_KEY }}"
  }.freeze
  RELEASE_CTL_SIGN_JOB = "ctl-macos"
  RELEASE_DESKTOP_JOB = "desktop-macos"
  RELEASE_DESKTOP_RUNNER = "macos-15"
  RELEASE_MACOS_SIGNING_ENVIRONMENT = %w[
    APPLE_DEVELOPER_ID_P12 APPLE_DEVELOPER_ID_PASSWORD
    APPLE_NOTARY_KEY APPLE_NOTARY_KEY_ID APPLE_NOTARY_ISSUER_ID
  ].to_h { |name| [name, "${{ secrets.#{name} }}"] }.freeze
  RELEASE_CTL_SIGN_STEP_POLICY = {
    "run" => "./scripts/release-ctl-sign.sh",
    "env" => RELEASE_MACOS_SIGNING_ENVIRONMENT
  }.freeze
  RELEASE_DESKTOP_SIGN_STEP_POLICY = {
    "run" => "./scripts/release-desktop-sign.sh",
    "env" => RELEASE_MACOS_SIGNING_ENVIRONMENT
  }.freeze
  RELEASE_SIGNING_JOBS = [*RELEASE_IMAGE_JOBS.keys, RELEASE_CTL_SIGN_JOB, RELEASE_DESKTOP_JOB].freeze
  RELEASE_PUBLISH_STEP_POLICY = {
    "run" => "./scripts/release-publish.sh",
    "env" => { "GH_TOKEN" => "${{ github.token }}" }.freeze
  }.freeze

  def self.release_sign_step_policy(arch)
    { "run" => "./scripts/release-sign.sh #{arch}", "env" => RELEASE_SIGNING_ENVIRONMENT }.freeze
  end

  def self.release_action_step_policy(identity, inputs = nil)
    step = { "uses" => "#{identity}@#{APPROVED_ACTIONS.fetch(identity).sha}" }
    step["with"] = inputs.freeze if inputs
    step.freeze
  end

  def self.release_image_job_policy(arch, runner)
    {
      "runs-on" => runner,
      "environment" => RELEASE_ENVIRONMENT,
      "timeout-minutes" => "360",
      "steps" => [
        release_action_step_policy("actions/checkout", { "persist-credentials" => "false" }),
        { "run" => "./scripts/release-runner-setup.sh" }.freeze,
        release_action_step_policy("cachix/install-nix-action"),
        { "run" => "./scripts/release-build.sh #{arch}" }.freeze,
        release_sign_step_policy(arch),
        release_action_step_policy(
          "actions/upload-artifact",
          { "name" => "image-#{arch}", "path" => "dist/", "if-no-files-found" => "error" }
        )
      ].freeze
    }.freeze
  end

  def self.release_ctl_job_policy(job, runner, targets)
    signed = job == RELEASE_CTL_SIGN_JOB
    policy = { "runs-on" => runner }
    policy["environment"] = RELEASE_ENVIRONMENT if signed
    policy.merge(
      "timeout-minutes" => "60",
      "steps" => [
        release_action_step_policy("actions/checkout", { "persist-credentials" => "false" }),
        *targets.map { |target| { "run" => "./scripts/release-ctl.sh #{target}" }.freeze },
        *(signed ? [RELEASE_CTL_SIGN_STEP_POLICY] : []),
        release_action_step_policy(
          "actions/upload-artifact",
          { "name" => job, "path" => "dist/", "if-no-files-found" => "error" }
        )
      ].freeze
    ).freeze
  end

  # The complete reviewed release workflow. Every key, step, and value must
  # match, so release.yml cannot gain jobs, steps, keys, or inputs.
  RELEASE_WORKFLOW_POLICY = {
    "name" => "release",
    "on" => RELEASE_TRIGGER_POLICY,
    "permissions" => TOP_LEVEL_PERMISSIONS,
    "jobs" => RELEASE_IMAGE_JOBS.to_h do |job, settings|
      [job, release_image_job_policy(settings.fetch(:arch), settings.fetch(:runner))]
    end.merge(
      RELEASE_CTL_JOBS.to_h do |job, settings|
        [job, release_ctl_job_policy(job, settings.fetch(:runner), settings.fetch(:targets))]
      end,
      RELEASE_DESKTOP_JOB => {
        "runs-on" => RELEASE_DESKTOP_RUNNER,
        "environment" => RELEASE_ENVIRONMENT,
        "timeout-minutes" => "120",
        "steps" => [
          release_action_step_policy("actions/checkout", { "persist-credentials" => "false" }),
          { "run" => "./scripts/release-desktop.sh" }.freeze,
          RELEASE_DESKTOP_SIGN_STEP_POLICY,
          release_action_step_policy(
            "actions/upload-artifact",
            { "name" => RELEASE_DESKTOP_JOB, "path" => "dist/", "if-no-files-found" => "error" }
          )
        ].freeze
      }.freeze,
      RELEASE_PUBLISH_JOB => {
        "needs" => (RELEASE_IMAGE_JOBS.keys + RELEASE_CTL_JOBS.keys + [RELEASE_DESKTOP_JOB]).freeze,
        "runs-on" => "ubuntu-24.04",
        "permissions" => RELEASE_PUBLISH_PERMISSIONS,
        "steps" => [
          release_action_step_policy("actions/checkout", { "persist-credentials" => "false" }),
          release_action_step_policy("actions/download-artifact", { "path" => "dist", "merge-multiple" => "true" }),
          release_action_step_policy("actions/attest-build-provenance", { "subject-path" => "dist/*" }),
          RELEASE_PUBLISH_STEP_POLICY
        ].freeze
      }.freeze
    ).freeze
  }.freeze
  EXECUTABLE_REDIRECTING_ENVIRONMENT = %w[
    BASH_ENV BASHOPTS ENV HOME PATH PATHEXT SHELLOPTS
    XDG_CONFIG_DIRS XDG_CONFIG_HOME XDG_DATA_DIRS XDG_DATA_HOME XDG_RUNTIME_DIR
  ].freeze
  CONTAINER_ENVIRONMENT_PREFIXES = %w[DOCKER_ CONTAINER_ CONTAINERS_ PODMAN_].freeze
  REQUIRED_RUST_SECURITY_JOB = "rust-security"
  REQUIRED_RUST_SECURITY_RUN_COMMANDS = [
    "sudo apt-get update",
    "sudo apt-get install --yes --no-install-recommends libayatana-appindicator3-dev " \
      "libgtk-3-dev librsvg2-dev libwebkit2gtk-4.1-dev libxdo-dev pkg-config",
    "cargo install --locked cargo-deny@0.20.2",
    "./scripts/check-rustsec.sh",
    "python3 -I scripts/test-check-rustsec-2024-0429.py",
    "cargo deny --locked --all-features --manifest-path Cargo.toml check -D warnings advisories licenses",
    "cargo deny --locked --all-features --manifest-path desktop/Cargo.toml check -D warnings advisories licenses",
    "./scripts/run-rustsec-2024-0429-regression.sh",
    "./scripts/check-cargo-cache-size.sh",
    "cargo check --locked --workspace --all-targets --manifest-path desktop/Cargo.toml"
  ].freeze
  REQUIRED_RUST_SECURITY_ENVIRONMENT = {
    "CARGO_PROFILE_DEV_DEBUG" => "0",
    "CARGO_PROFILE_TEST_DEBUG" => "0",
    "CARGO_INCREMENTAL" => "0",
    "RUSTUP_TOOLCHAIN" => RUST_TOOLCHAIN_VERSION
  }.freeze
  REQUIRED_RUST_SECURITY_STEPS = [
    ["uses", "actions/checkout@11d5960a326750d5838078e36cf38b85af677262"],
    ["run", REQUIRED_RUST_SECURITY_RUN_COMMANDS[0]],
    ["run", REQUIRED_RUST_SECURITY_RUN_COMMANDS[1]],
    ["uses", "dtolnay/rust-toolchain@683b588c487a69d01f6c6ddf40f036ff682cc2c8"],
    *REQUIRED_RUST_SECURITY_RUN_COMMANDS.drop(2).map { |command| ["run", command] }
  ].map(&:freeze).freeze
  REQUIRED_RUST_SECURITY_JOB_KEYS = %w[runs-on env steps].freeze

  attr_reader :errors, :local_action_dependencies, :local_action_references,
              :local_node_executables, :scanned_sources, :budget

  def self.rustup_toolchain_override_name(name)
    utf8 = name.dup.force_encoding(Encoding::UTF_8)
    return unless utf8.valid_encoding?

    portable = utf8.unicode_normalize(:nfkc).downcase.tr("\\", "/")
    segments = portable.split("/", -1)
    segments.shift while segments.first == "."
    return unless segments.length == 1

    canonical = segments.first
    canonical if RUSTUP_TOOLCHAIN_OVERRIDE_NAMES.include?(canonical)
  rescue Encoding::CompatibilityError, Encoding::InvalidByteSequenceError
    nil
  end

  SourceFile = Struct.new(
    :path, :label, :source, :workflow, :candidate_size, :budgeted, :local_action_path,
    keyword_init: true
  )
  ScannedSource = Struct.new(:label, :digest, keyword_init: true)

  def initialize(
    root,
    repository_directory: nil,
    local_action_policies: APPROVED_LOCAL_ACTIONS,
    budget: WorkflowResourceBudget.new
  )
    @root = Pathname(root).expand_path
    @repository_directory = repository_directory
    @local_action_policies = local_action_policies
    @budget = budget
    @errors = []
    @local_action_dependencies = []
    @local_action_references = []
    @local_action_invocations = []
    @local_action_input_manifests = {}
    @local_node_executables = []
    @scanned_sources = []
  end

  def check
    files = discover_yaml_sources(@root.join(".github"))
    check_sources(files)
    validate_pinned_tree(files)

    errors
  rescue WorkflowResourceBudget::Exceeded
    @budget.fail_closed(errors)
    errors
  ensure
    @directories&.reverse_each { |directory| close_directory(directory.stream) }
    close_directory(@root_directory) if @root_directory
  end

  def check_sources(files, require_workflow: true)
    workflows = files.select(&:workflow)

    add_error(".github/workflows contains no workflow files") if require_workflow && workflows.empty?

    files.each do |file|
      @budget.check!
      source = source_for(file)
      next unless source

      @scanned_sources << ScannedSource.new(label: file.label, digest: Digest::SHA256.hexdigest(source))
      parsed = parse(file.path, source)
      next unless parsed

      check_common(parsed, workflow: file.workflow)
      if file.workflow
        check_workflow(parsed)
      elsif file.label == FUNDING_FILE
        check_funding(parsed)
      elsif file.label == SECRET_SCANNING_FILE
        check_secret_scanning(parsed)
      else
        local_action_path = file.is_a?(SourceFile) ? file.local_action_path : nil
        check_action_metadata(parsed, local_action_path)
      end
    ensure
      source = nil
      parsed = nil
    end

    errors
  end

  private

  ParsedYaml = Struct.new(:path, :label, :source, :lines, :root, keyword_init: true)
  LocalActionDependency = Struct.new(:path, :label, :line, keyword_init: true)
  LocalActionReference = Struct.new(:path, :label, :line, keyword_init: true)
  LocalActionInvocation = Struct.new(:path, :label, :line, :input_names, :resolved, keyword_init: true)
  LocalNodeExecutable = Struct.new(:action_path, :relative_path, :field, :label, :line, keyword_init: true)
  Directory = Struct.new(:path, :label, :components, :stream, :parent, :name, :fingerprint, keyword_init: true)
  YamlFile = Struct.new(:path, :label, :components, :parent, :name, :fingerprint, :size, :workflow, keyword_init: true)
  RemoteActionReference = Struct.new(:owner, :repository, :path, :ref, keyword_init: true) do
    def canonical_identity
      # GitHub owner and repository lookup is ASCII case-insensitive. Action
      # subpaths and refs retain their spelling because Git and the runner may
      # treat them as case-sensitive.
      repository_identity = "#{owner.tr("A-Z", "a-z")}/#{repository.tr("A-Z", "a-z")}"
      path ? "#{repository_identity}/#{path}" : repository_identity
    end
  end

  def discover_yaml_sources(github)
    @directories = []
    # The caller-selected repository root is the trust boundary. Pin it once;
    # every .github component is then opened relative to this descriptor.
    @root_directory = Dir.open(@root.to_s)
    @root_fingerprint = fingerprint(directory_stat(@root_directory))
    files = []
    root = Directory.new(path: @root, label: ".", components: [], stream: @root_directory)
    github_directory = open_directory(root, ".github", github, [], missing_ok: true)
    walk_directory(github, github_directory, files) if github_directory
    files.sort_by { |file| file.label.b }
  end

  # Retain the path-only discovery interface for callers that audit the
  # checker's coverage. The checker itself uses the pinned sources above.
  def discover_yaml_files(github)
    discover_yaml_sources(github).map(&:path)
  ensure
    @directories&.reverse_each { |directory| close_directory(directory.stream) }
    close_directory(@root_directory) if @root_directory
  end

  def walk_directory(directory, handle, files)
    @budget.check!
    names = []
    handle.stream.each_child do |name|
      @budget.consume(:filesystem_entries)
      names << name
    end
    names.sort_by!(&:b)
    names.each do |name|
      @budget.check!
      components = handle.components + [name]
      path = directory.join(name)
      stat = lstat_entry(path, label_for(components))
      next unless stat

      if stat.symlink?
        report_symlink(label_for(components))
      elsif stat.directory?
        child = open_directory(handle, name, path, components, expected: stat)
        walk_directory(path, child, files) if child
      elsif stat.file?
        next unless YAML_EXTENSIONS.include?(File.extname(name))

        file = open_yaml_file(handle, name, path, components, stat)
        files << file if file
      else
        add_error("#{label_for(components)} has unsupported file type #{stat.ftype.inspect}")
      end
    end
  rescue SystemCallError => error
    report_filesystem_error(handle.label, error)
  end

  def open_directory(parent, name, path, components, expected: nil, missing_ok: false)
    label = components.empty? ? ".github" : label_for(components)
    expected ||= lstat_entry(path, label, missing_ok: missing_ok)
    return unless expected
    if expected.symlink?
      report_symlink(label)
      return
    end
    unless expected.directory?
      add_error("#{label} is not a directory")
      return
    end

    @budget.observe(:traversal_depth, components.length)
    @budget.consume(:directories)

    io = open_relative(parent, name, path, label, expected)
    return unless io

    stream = Dir.open(path.to_s)
    stream_stat = directory_stat(stream)
    current = path.lstat
    unless same_object?(expected, stream_stat) && same_object?(current, stream_stat)
      add_error("#{label} changed or was replaced while it was opened")
      stream.close
      return
    end

    directory = Directory.new(
      path: path,
      label: label,
      components: components,
      stream: stream,
      parent: parent,
      name: name,
      fingerprint: fingerprint(stream_stat)
    )
    @directories << directory
    keep_stream = true
    directory
  rescue Errno::ENOENT
    add_error("#{label} changed or disappeared during scan") unless missing_ok
    nil
  rescue SystemCallError => error
    report_filesystem_error(label, error)
    nil
  ensure
    io&.close unless io&.closed?
    close_directory(stream) if stream && !keep_stream
  end

  def open_yaml_file(parent, name, path, components, expected)
    label = label_for(components)
    io = open_relative(parent, name, path, label, expected)
    return unless io

    opened = io.stat
    @budget.consume(:yaml_files)
    @budget.consume(:candidate_bytes, opened.size)

    YamlFile.new(
      path: path,
      label: label,
      components: components,
      parent: parent,
      name: name,
      fingerprint: fingerprint(opened),
      size: opened.size,
      workflow: components.length == 2 && components.first == "workflows"
    )
  rescue SystemCallError => error
    report_filesystem_error(label, error)
    nil
  ensure
    io&.close unless io&.closed?
  end

  def source_for(file)
    unless file.is_a?(YamlFile)
      unless file.budgeted
        @budget.consume(:yaml_files)
        @budget.consume(:candidate_bytes, file.candidate_size || file.source.bytesize)
      end
      return file.source
    end

    io = PosixOpenAt.open(file.parent.stream.fileno, file.name)
    opened = io.stat
    unless fingerprint(opened) == file.fingerprint
      add_error("#{file.label} changed or was replaced while it was opened")
      return
    end
    read_yaml_file(file.path, io, opened)
  rescue Errno::ELOOP
    report_symlink(file.label)
    nil
  rescue SystemCallError => error
    report_filesystem_error(file.label, error)
    nil
  ensure
    io&.close unless io&.closed?
  end

  def open_relative(parent, name, _path, label, expected)
    io = PosixOpenAt.open(parent.stream.fileno, name)
    opened = io.stat
    unless same_object?(expected, opened)
      add_error("#{label} changed or was replaced while it was opened")
      io.close
      return
    end
    keep_io = true
    io
  rescue Errno::ELOOP
    report_symlink(label)
    nil
  rescue SystemCallError => error
    report_filesystem_error(label, error)
    nil
  ensure
    io&.close if io && !keep_io && !io.closed?
  end

  def read_yaml_file(path, io, opened)
    source = io.read(MAX_SOURCE_BYTES + 1)
    opened_after_read = io.stat
    current = path.lstat
    # Some filesystems leave the opened inode metadata unchanged when its path
    # is renamed. Check both the descriptor and its path after the read.
    unless same_object?(opened, opened_after_read) && same_object?(opened, current)
      label = path.relative_path_from(@root).to_s
      report_symlink(label) if current.symlink?
      add_error("#{label} changed while it was read")
      return
    end
    source
  rescue Errno::ENOENT
    add_error("#{path.relative_path_from(@root)} changed or disappeared while it was read")
    nil
  end

  def validate_pinned_tree(files)
    files.each { |file| validate_pinned_entry(file) }
    @directories.reverse_each { |directory| validate_pinned_entry(directory) }
    if fingerprint(directory_stat(@root_directory)) != @root_fingerprint
      add_error("repository root changed during .github scan")
    end
  end

  def validate_pinned_entry(entry)
    current = entry.path.lstat
    if current.symlink?
      report_symlink(entry.label)
      return
    end

    io = PosixOpenAt.open(entry.parent.stream.fileno, entry.name)
    if fingerprint(current) != entry.fingerprint || fingerprint(io.stat) != entry.fingerprint
      add_error("#{entry.label} changed or was replaced during scan")
    end
  rescue Errno::ELOOP
    report_symlink(entry.label)
  rescue Errno::ENOENT
    add_error("#{entry.label} changed or disappeared during scan")
  rescue SystemCallError => error
    report_filesystem_error(entry.label, error)
  ensure
    io&.close unless io&.closed?
  end

  def lstat_entry(path, label, missing_ok: false)
    path.lstat
  rescue Errno::ENOENT
    add_error("#{label} changed or disappeared during scan") unless missing_ok
    nil
  rescue SystemCallError => error
    report_filesystem_error(label, error)
    nil
  end

  def directory_stat(directory)
    IO.new(directory.fileno, autoclose: false).stat
  end

  def close_directory(directory)
    directory.close
  rescue IOError
    nil
  end

  def fingerprint(stat)
    [
      stat.dev,
      stat.ino,
      stat.ftype,
      stat.mode,
      stat.size,
      stat.mtime.to_i,
      stat.mtime.nsec,
      stat.ctime.to_i,
      stat.ctime.nsec
    ]
  end

  def same_object?(left, right)
    fingerprint(left) == fingerprint(right)
  end

  def label_for(components)
    File.join(".github", *components)
  end

  def report_symlink(label)
    message = if label == ".github"
                ".github is a symlink; symlinked directories are not allowed"
              else
                "#{label} is a symlink; symlinks under .github are not allowed"
              end
    add_error(message)
  end

  def report_filesystem_error(label, error)
    raise error if error.is_a?(Errno::EACCES) || error.is_a?(Errno::EPERM)

    add_error("#{label} could not be inspected safely: #{error.message}")
  end

  class YamlResourceLimitError < StandardError
    attr_reader :line

    def initialize(message, line)
      super(message)
      @line = line
    end
  end

  class ResourceLimitedTreeBuilder < Psych::TreeBuilder
    # libyaml creates each scalar string before calling this handler. The source
    # limit bounds that parser-level work; the event limits stop AST growth.
    def initialize(budget)
      super()
      @budget = budget
      @node_count = 0
      @nesting = 0
      @event_line = 0
    end

    def event_location(start_line, start_column, end_line, end_column)
      @event_line = start_line
      super
    end

    def start_stream(encoding)
      count_node
      super
    end

    def start_document(version, tag_directives, implicit)
      @budget.consume(:yaml_documents)
      count_node
      super
    end

    def scalar(value, anchor, tag, plain, quoted, style)
      if value.bytesize > MAX_SCALAR_BYTES
        limit!("scalar exceeds #{MAX_SCALAR_BYTES} bytes")
      end
      @budget.consume(:scalar_bytes, value.bytesize)
      count_node
      super
    end

    def alias(anchor)
      @budget.consume(:yaml_aliases)
      count_node
      super
    end

    def start_sequence(anchor, tag, implicit, style)
      start_collection
      super
    end

    def end_sequence
      node = super
      @nesting -= 1
      node
    end

    def start_mapping(anchor, tag, implicit, style)
      start_collection
      super
    end

    def end_mapping
      node = super
      @nesting -= 1
      node
    end

    private

    def count_node
      @node_count += 1
      @budget.consume(:ast_nodes)
      limit!("AST exceeds #{MAX_AST_NODES} nodes") if @node_count > MAX_AST_NODES
    end

    def start_collection
      @nesting += 1
      limit!("nesting exceeds #{MAX_NESTING} collections") if @nesting > MAX_NESTING
      count_node
    end

    def limit!(message)
      raise YamlResourceLimitError.new(message, @event_line + 1)
    end
  end

  def parse(path, source)
    label = path.relative_path_from(@root).to_s
    if source.bytesize > MAX_SOURCE_BYTES
      add_error("#{label} exceeds YAML source limit of #{MAX_SOURCE_BYTES} bytes")
      return
    end

    builder = ResourceLimitedTreeBuilder.new(@budget)
    @budget.within_deadline { Psych::Parser.new(builder).parse(source, label) }
    stream = builder.root

    unless stream.children.length == 1
      add_error("#{label} must contain exactly one YAML document")
      return
    end

    root = stream.children.first.root
    unless root.is_a?(Psych::Nodes::Mapping)
      add_error("#{label} must contain one non-empty mapping document")
      return
    end

    parsed = ParsedYaml.new(path: path, label: label, source: source, lines: source.lines, root: root)
    validate_yaml_tree(parsed, root)
    parsed
  rescue YamlResourceLimitError => error
    add_error("#{label}:#{error.line} #{error.message}")
    nil
  rescue Psych::SyntaxError => error
    add_error("#{label}:#{error.line}:#{error.column} is not valid YAML: #{error.problem}")
    nil
  rescue EncodingError, ArgumentError => error
    add_error("#{label} could not be parsed unambiguously: #{error.message}")
    nil
  rescue SystemStackError
    add_error("#{label} could not be parsed safely: YAML exhausted the parser stack")
    nil
  end

  def validate_yaml_tree(parsed, root)
    stack = [root]
    until stack.empty?
      node = stack.pop
      if node.is_a?(Psych::Nodes::Alias)
        add_node_error(parsed, node, "YAML aliases are not supported")
        next
      end

      add_node_error(parsed, node, "YAML anchors are not supported") if node.respond_to?(:anchor) && node.anchor
      add_node_error(parsed, node, "explicit YAML tags are not supported") if node.respond_to?(:tag) && node.tag

      if node.is_a?(Psych::Nodes::Mapping)
        seen = {}
        node.children.each_slice(2) do |key, _value|
          unless key.is_a?(Psych::Nodes::Scalar)
            add_node_error(parsed, key, "mapping keys must be scalars")
            next
          end

          if seen.key?(key.value)
            add_node_error(parsed, key, "duplicate mapping key #{key.value.inspect}")
          else
            seen[key.value] = true
          end
          add_node_error(parsed, key, "YAML merge keys are not supported") if key.value == "<<"
        end
      end

      children = node.respond_to?(:children) ? node.children : nil
      children.reverse_each { |child| stack << child } if children
    end
  end

  def check_common(parsed, workflow: false)
    reusable_job_uses = workflow ? reusable_workflow_use_nodes(parsed.root) : []
    service_images = workflow ? workflow_service_image_nodes(parsed.root) : []
    each_mapping(parsed.root) do |mapping|
      mapping_pairs(mapping).each do |key, value|
        next unless key.is_a?(Psych::Nodes::Scalar)

        case key.value
        when "uses"
          check_uses(parsed, key, value) unless reusable_job_uses.include?(value.object_id)
        when "image"
          check_container_image(parsed, value) unless service_images.include?(value.object_id)
        when "container"
          check_container_image(parsed, value) if value.is_a?(Psych::Nodes::Scalar)
        when "run"
          check_run_command(parsed, value)
        when "steps"
          check_checkout_sequence(parsed, value)
        when "env"
          check_environment(parsed, value)
        end
      end

      check_runtime_version(parsed, mapping)
      check_approved_action_step(parsed, mapping)
    end
  end

  def reusable_workflow_use_nodes(root)
    jobs = mapping_value(root, "jobs")
    return [] unless jobs.is_a?(Psych::Nodes::Mapping)

    mapping_pairs(jobs).each_with_object([]) do |(_job_key, job), uses|
      next unless job.is_a?(Psych::Nodes::Mapping)

      node = mapping_value(job, "uses")
      uses << node.object_id if node
    end
  end

  def workflow_service_image_nodes(root)
    jobs = mapping_value(root, "jobs")
    return [] unless jobs.is_a?(Psych::Nodes::Mapping)

    mapping_pairs(jobs).each_with_object([]) do |(_job_key, job), images|
      next unless job.is_a?(Psych::Nodes::Mapping)

      services = mapping_value(job, "services")
      next unless services.is_a?(Psych::Nodes::Mapping)

      service_image_nodes(services).each { |image| images << image.object_id }
    end
  end

  def check_workflow(parsed)
    root = parsed.root
    check_workflow_trigger_policy(parsed, root)

    permissions = mapping_value(root, "permissions")
    if permissions.nil?
      add_error("#{parsed.label} must declare top-level permissions")
    else
      check_top_level_permissions(parsed, permissions)
    end

    workflow_environment = read_environment(parsed, mapping_value(root, "env"), "workflow")
    workflow_defaults = read_run_defaults(parsed, mapping_value(root, "defaults"), "workflow")

    jobs = mapping_value(root, "jobs")
    return unless jobs.is_a?(Psych::Nodes::Mapping)

    if parsed.label == ".github/workflows/ci.yml"
      check_required_rust_security_job(parsed, jobs, workflow_defaults)
    end
    check_release_workflow(parsed, root) if parsed.label == RELEASE_WORKFLOW

    credential_nodes = []
    reusable_jobs = []
    mapping_pairs(jobs).each do |job_key, job|
      next unless job_key.is_a?(Psych::Nodes::Scalar)

      unless job.is_a?(Psych::Nodes::Mapping)
        add_node_error(parsed, job, "job #{job_key.value.inspect} must be a mapping")
        next
      end

      job_permissions = mapping_value(job, "permissions")
      if job_permissions && !release_publish_permissions?(parsed, job_key, job_permissions)
        check_job_permissions(parsed, job_permissions, "job #{job_key.value.inspect}")
      end
      check_job_environment(parsed, job_key, job)

      if mapping_value(job, "uses")
        reusable_jobs << job
        check_reusable_workflow_job(parsed, job_key, job)
      else
        credential_nodes.concat(approved_release_credential_nodes(parsed, job_key, job))
        check_ordinary_job(parsed, job_key, job, workflow_environment, workflow_defaults)
      end
    end

    check_credential_expressions(parsed, root, credential_nodes, reusable_jobs)
  end

  def check_release_workflow(parsed, root)
    return if yaml_node_matches_policy?(root, RELEASE_WORKFLOW_POLICY)

    jobs = mapping_value(root, "jobs")
    mismatched = RELEASE_WORKFLOW_POLICY.fetch("jobs").reject do |name, policy|
      jobs.is_a?(Psych::Nodes::Mapping) && yaml_node_matches_policy?(mapping_value(jobs, name), policy)
    end.keys
    detail = mismatched.empty? ? "" : " (differs in job #{mismatched.join(', ')})"
    add_error("#{parsed.label} must match the reviewed release workflow exactly#{detail}")
  end

  def release_image_job(parsed, job_key)
    return unless parsed.label == RELEASE_WORKFLOW

    RELEASE_IMAGE_JOBS[job_key.value]
  end

  def release_job_runner(parsed, job_key)
    return unless parsed.label == RELEASE_WORKFLOW

    return RELEASE_DESKTOP_RUNNER if job_key.value == RELEASE_DESKTOP_JOB

    (RELEASE_IMAGE_JOBS[job_key.value] || RELEASE_CTL_JOBS[job_key.value])&.fetch(:runner)
  end

  def release_publish_permissions?(parsed, job_key, permissions)
    parsed.label == RELEASE_WORKFLOW &&
      job_key.value == RELEASE_PUBLISH_JOB &&
      yaml_node_matches_policy?(permissions, RELEASE_PUBLISH_PERMISSIONS)
  end

  # Deployment environments expose environment secrets to a job. Only the
  # release image jobs, ctl-macos, and desktop-macos may bind to one, and only
  # to the protected release environment.
  def check_job_environment(parsed, job_key, job)
    environment = mapping_value(job, "environment")
    return unless environment

    signing_job = parsed.label == RELEASE_WORKFLOW && RELEASE_SIGNING_JOBS.include?(job_key.value)
    return if signing_job && yaml_node_matches_policy?(environment, RELEASE_ENVIRONMENT)

    add_node_error(
      parsed,
      environment,
      "job #{job_key.value.inspect} environment is allowed only as environment: #{RELEASE_ENVIRONMENT} " \
      "on the #{RELEASE_SIGNING_JOBS[0...-1].join(', ')} and #{RELEASE_SIGNING_JOBS.last} jobs of #{RELEASE_WORKFLOW}"
    )
  end

  def approved_release_step_environment(parsed, job_key, step)
    return {} unless parsed.label == RELEASE_WORKFLOW

    image_job = release_image_job(parsed, job_key)
    if image_job && yaml_node_matches_policy?(step, self.class.release_sign_step_policy(image_job.fetch(:arch)))
      return RELEASE_SIGNING_ENVIRONMENT.transform_values { |value| [value] }
    end
    if job_key.value == RELEASE_CTL_SIGN_JOB && yaml_node_matches_policy?(step, RELEASE_CTL_SIGN_STEP_POLICY)
      return RELEASE_MACOS_SIGNING_ENVIRONMENT.transform_values { |value| [value] }
    end
    if job_key.value == RELEASE_DESKTOP_JOB && yaml_node_matches_policy?(step, RELEASE_DESKTOP_SIGN_STEP_POLICY)
      return RELEASE_MACOS_SIGNING_ENVIRONMENT.transform_values { |value| [value] }
    end
    if job_key.value == RELEASE_PUBLISH_JOB && yaml_node_matches_policy?(step, RELEASE_PUBLISH_STEP_POLICY)
      return RELEASE_PUBLISH_STEP_POLICY.fetch("env").transform_values { |value| [value] }
    end

    {}
  end

  def approved_release_credential_nodes(parsed, job_key, job)
    steps = mapping_value(job, "steps")
    return [] unless steps.is_a?(Psych::Nodes::Sequence)

    steps.children.each_with_object([]) do |step, nodes|
      next unless step.is_a?(Psych::Nodes::Mapping)
      next if approved_release_step_environment(parsed, job_key, step).empty?

      mapping_pairs(mapping_value(step, "env")).each { |_name, value| nodes << value }
    end
  end

  # `if` values are expressions with or without ${{ }}; elsewhere only ${{ }}
  # evaluates. Reusable-workflow jobs are skipped because their secrets and
  # inputs must exactly match an approved policy.
  def check_credential_expressions(parsed, root, approved_nodes, reusable_jobs)
    stack = [[root, nil]]
    until stack.empty?
      node, key = stack.pop
      next if reusable_jobs.any? { |job| job.equal?(node) }

      case node
      when Psych::Nodes::Mapping
        mapping_pairs(node).each do |name, value|
          stack << [value, name.is_a?(Psych::Nodes::Scalar) ? name.value : nil]
        end
      when Psych::Nodes::Sequence
        node.children.each { |child| stack << [child, key] }
      when Psych::Nodes::Scalar
        next unless key == "if" || node.value.include?("${{")
        next unless CREDENTIAL_EXPRESSION.match?(node.value)
        next if approved_nodes.any? { |approved| approved.equal?(node) }

        add_node_error(
          parsed,
          node,
          "expression references secrets or a token outside the approved release signing and publish steps"
        )
      end
    end
  end

  def check_required_rust_security_job(parsed, jobs, workflow_defaults)
    matches = mapping_pairs(jobs).select do |key, _job|
      key.is_a?(Psych::Nodes::Scalar) && key.value == REQUIRED_RUST_SECURITY_JOB
    end
    unless matches.one?
      add_error(
        "#{parsed.label} must contain exactly one #{REQUIRED_RUST_SECURITY_JOB.inspect} job"
      )
      return
    end

    _job_key, job = matches.first
    unless job.is_a?(Psych::Nodes::Mapping)
      add_node_error(parsed, job, "job #{REQUIRED_RUST_SECURITY_JOB.inspect} must be a mapping")
      return
    end

    mapping_pairs(job).each do |key, _value|
      next if key.is_a?(Psych::Nodes::Scalar) && REQUIRED_RUST_SECURITY_JOB_KEYS.include?(key.value)

      name = key.is_a?(Psych::Nodes::Scalar) ? key.value.inspect : "a non-scalar key"
      add_node_error(
        parsed,
        key,
        "job #{REQUIRED_RUST_SECURITY_JOB.inspect} contains bypass-capable or unsupported key #{name}"
      )
    end

    runs_on = mapping_value(job, "runs-on")
    unless runs_on.is_a?(Psych::Nodes::Scalar) && runs_on.value == "ubuntu-24.04"
      add_node_error(
        parsed,
        runs_on || job,
        "job #{REQUIRED_RUST_SECURITY_JOB.inspect} must run on ubuntu-24.04"
      )
    end

    environment = mapping_value(job, "env")
    actual_environment = if environment.is_a?(Psych::Nodes::Mapping)
      mapping_pairs(environment).each_with_object({}) do |(key, value), found|
        next unless key.is_a?(Psych::Nodes::Scalar) && value.is_a?(Psych::Nodes::Scalar)

        found[key.value] = value.value
      end
    end
    unless actual_environment == REQUIRED_RUST_SECURITY_ENVIRONMENT
      add_node_error(
        parsed,
        environment || job,
        "job #{REQUIRED_RUST_SECURITY_JOB.inspect} environment must exactly pin Rust and disable debug info and incremental builds"
      )
    end

    # The exact job-key and run-step policies below reject job defaults and
    # step-local working directories. Workflow defaults are the remaining
    # inheritance path into these trusted-looking commands.
    working_directory = workflow_defaults["working-directory"]
    if working_directory
      add_node_error(
        parsed,
        working_directory,
        "job #{REQUIRED_RUST_SECURITY_JOB.inspect} run steps must execute from the repository root and must not inherit workflow defaults.run.working-directory"
      )
    end

    steps = mapping_value(job, "steps")
    unless steps.is_a?(Psych::Nodes::Sequence)
      add_node_error(parsed, steps || job, "job #{REQUIRED_RUST_SECURITY_JOB.inspect} must contain steps")
      return
    end

    run_steps = steps.children.each_with_object([]) do |step, found|
      next unless step.is_a?(Psych::Nodes::Mapping)

      run = mapping_value(step, "run")
      found << [step, run] if run.is_a?(Psych::Nodes::Scalar)
    end
    actual_commands = run_steps.map { |_step, run| run.value }

    actual_steps = steps.children.map do |step|
      next ["invalid", nil] unless step.is_a?(Psych::Nodes::Mapping)

      run = mapping_value(step, "run")
      uses = mapping_value(step, "uses")
      if run.is_a?(Psych::Nodes::Scalar) && uses.nil?
        ["run", run.value]
      elsif uses.is_a?(Psych::Nodes::Scalar) && run.nil?
        ["uses", uses.value]
      else
        ["invalid", nil]
      end
    end
    unless actual_steps == REQUIRED_RUST_SECURITY_STEPS
      add_error(
        "#{parsed.label} #{REQUIRED_RUST_SECURITY_JOB.inspect} steps must match the reviewed pinned sequence without extras"
      )
    end

    REQUIRED_RUST_SECURITY_RUN_COMMANDS.each do |command|
      count = actual_commands.count(command)
      add_error("#{parsed.label} #{REQUIRED_RUST_SECURITY_JOB.inspect} must run #{command.inspect} exactly once") unless count == 1
    end

    unless actual_commands == REQUIRED_RUST_SECURITY_RUN_COMMANDS
      add_error(
        "#{parsed.label} #{REQUIRED_RUST_SECURITY_JOB.inspect} run commands must match the reviewed order without extras"
      )
    end

    run_steps.each do |step, run|
      next unless REQUIRED_RUST_SECURITY_RUN_COMMANDS.include?(run.value)

      keys = mapping_pairs(step).each_with_object([]) do |(key, _value), found|
        found << key.value if key.is_a?(Psych::Nodes::Scalar)
      end
      next if keys == ["run"]

      add_node_error(
        parsed,
        step,
        "required Rust security step #{run.value.inspect} must contain only run"
      )
    end
  end

  def check_ordinary_job(parsed, job_key, job, workflow_environment, workflow_defaults)
    location = "job #{job_key.value.inspect}"
    mapping_pairs(job).each do |key, _value|
      next unless key.is_a?(Psych::Nodes::Scalar) && REUSABLE_ONLY_JOB_KEYS.include?(key.value)

      add_node_error(parsed, key, "#{location} mixes reusable-workflow key #{key.value.inspect} with an ordinary job")
    end

    release_runner = release_job_runner(parsed, job_key)
    runner_os = runner_os(parsed, mapping_value(job, "runs-on"), location, release_runner: release_runner)
    postgres_service = check_job_services(parsed, job_key, job, location)
    job_environment = read_environment(parsed, mapping_value(job, "env"), location)
    job_defaults = read_run_defaults(parsed, mapping_value(job, "defaults"), location)
    steps = mapping_value(job, "steps")
    unless steps.is_a?(Psych::Nodes::Sequence)
      if postgres_service
        add_node_error(parsed, steps || job, "#{location} with the approved PostgreSQL service must contain a steps sequence")
      end
      return
    end

    check_local_action_job_environment(parsed, job, steps, location)

    container = mapping_value(job, "container")
    effective_defaults = workflow_defaults.merge(job_defaults)

    steps.children.each_with_index do |step, index|
      next unless step.is_a?(Psych::Nodes::Mapping)

      step_location = "#{location} step #{index + 1}"
      approved_environment = approved_postgres_step_environment(postgres_service, step)
        .merge(approved_release_step_environment(parsed, job_key, step))
      step_environment = read_environment(
        parsed,
        mapping_value(step, "env"),
        step_location,
        approved_environment: approved_environment
      )
      run = mapping_value(step, "run")
      next unless run

      unless run.is_a?(Psych::Nodes::Scalar)
        add_node_error(parsed, run, "#{step_location} run must be a scalar")
        next
      end

      # GitHub merges env by variable name and defaults.run by property, with
      # the most specific scope winning. Build both effective views even though
      # declarations are checked at their own scope too, so overrides cannot
      # hide an unsafe parent value.
      merge_environment(parsed, [workflow_environment, job_environment, step_environment], runner_os)
      shell = mapping_value(step, "shell") || effective_defaults["shell"]
      working_directory = mapping_value(step, "working-directory") || effective_defaults["working-directory"]
      check_effective_shell(parsed, run, shell, runner_os, !container.nil?, step_location)
      check_working_directory(parsed, working_directory, step_location) if working_directory
    end

    check_postgres_ci_steps(parsed, steps, location) if postgres_service
  end

  def check_job_services(parsed, job_key, job, location)
    services = mapping_value(job, "services")
    return false unless services

    service_image_nodes(services).each { |image| check_postgres_service_image(parsed, image) }
    policy = { "postgres" => POSTGRES_SERVICE_POLICY }
    approved = job_key.value == "rust" && yaml_node_matches_policy?(services, policy)
    unless approved
      add_node_error(
        parsed,
        services,
        "#{location} services must be the exact approved loopback PostgreSQL service on the rust job"
      )
    end
    approved
  end

  def service_image_nodes(services)
    return [] unless services.is_a?(Psych::Nodes::Mapping)

    mapping_pairs(services).each_with_object([]) do |(_key, service), images|
      next unless service.is_a?(Psych::Nodes::Mapping)

      image = mapping_value(service, "image")
      images << image if image
    end
  end

  def check_postgres_service_image(parsed, image)
    return if image.is_a?(Psych::Nodes::Scalar) && image.value.strip == POSTGRES_SERVICE_IMAGE

    check_container_image(parsed, image)
  end

  def approved_postgres_step_environment(postgres_service, step)
    return {} unless postgres_service
    return { "PGPASSWORD" => [POSTGRES_ADMIN_PASSWORD] } if yaml_node_matches_policy?(step, POSTGRES_BOOTSTRAP_STEP_POLICY)
    return { "DATABASE_URL" => [POSTGRES_DATABASE_URL] } if yaml_node_matches_policy?(step, POSTGRES_TEST_STEP_POLICY)

    {}
  end

  def check_postgres_ci_steps(parsed, steps, location)
    bootstrap = []
    tests = []
    steps.children.each_with_index do |step, index|
      bootstrap << index if yaml_node_matches_policy?(step, POSTGRES_BOOTSTRAP_STEP_POLICY)
      tests << index if yaml_node_matches_policy?(step, POSTGRES_TEST_STEP_POLICY)
    end
    unless bootstrap.one?
      add_node_error(parsed, steps, "#{location} must contain exactly one approved PostgreSQL role bootstrap step")
    end
    unless tests.one?
      add_node_error(parsed, steps, "#{location} must contain exactly one SQLx test step with the approved DATABASE_URL")
    end
    if bootstrap.one? && tests.one? && bootstrap.first >= tests.first
      add_node_error(parsed, steps, "#{location} PostgreSQL role bootstrap step must precede the SQLx test step")
    end
  end

  def check_reusable_workflow_job(parsed, job_key, job)
    location = "job #{job_key.value.inspect}"
    mapping_pairs(job).each do |key, _value|
      next unless key.is_a?(Psych::Nodes::Scalar)
      next if REUSABLE_WORKFLOW_JOB_KEYS.include?(key.value)

      add_node_error(parsed, key, "#{location} reusable workflow contains unsupported key #{key.value.inspect}")
    end

    uses = mapping_value(job, "uses")
    workflow = reusable_workflow_reference(uses)
    unless workflow
      add_node_error(parsed, uses, "#{location} must use a statically identified remote reusable workflow")
      return
    end

    identity = workflow.canonical_identity
    policy = approved_reusable_workflows[identity]
    unless policy && workflow.ref == policy.fetch(:sha)
      add_node_error(
        parsed,
        uses,
        "#{location} reusable workflow #{identity}@#{workflow.ref} is outside the approved identity and SHA policy"
      )
      return
    end

    check_reusable_permissions(parsed, job, policy, location)
    check_reusable_secrets(parsed, job, policy, location)
    check_reusable_inputs(parsed, job, policy, location)
  end

  def reusable_workflow_reference(node)
    return unless node.is_a?(Psych::Nodes::Scalar)

    reference = remote_action_reference(node.value)
    return unless reference&.path && REUSABLE_WORKFLOW_PATH.match?(reference.path)
    return unless SHA_40.match?(reference.ref)

    reference
  end

  def approved_reusable_workflows
    APPROVED_REUSABLE_WORKFLOWS
  end

  def check_reusable_permissions(parsed, job, policy, location)
    permissions = mapping_value(job, "permissions")
    unless permissions
      return if policy.fetch(:inherit_permissions, false)

      add_node_error(parsed, job, "#{location} reusable workflow must declare approved permissions instead of inheriting them")
      return
    end

    check_reusable_mapping(
      parsed,
      permissions,
      policy.fetch(:permissions, {}),
      "#{location} reusable workflow permissions"
    )
  end

  def check_reusable_secrets(parsed, job, policy, location)
    secrets = mapping_value(job, "secrets")
    approved = policy.fetch(:secrets, {})
    return if secrets.nil? && approved.empty?

    if secrets.is_a?(Psych::Nodes::Scalar) && secrets.value == "inherit"
      return if policy.fetch(:inherit_secrets, false)

      add_node_error(parsed, secrets, "#{location} reusable workflow must not inherit caller secrets")
      return
    end

    check_reusable_mapping(
      parsed,
      secrets,
      approved,
      "#{location} reusable workflow secrets"
    )
  end

  def check_reusable_inputs(parsed, job, policy, location)
    inputs = mapping_value(job, "with")
    approved = policy.fetch(:with, {})
    return if inputs.nil? && approved.empty?

    check_reusable_mapping(parsed, inputs, approved, "#{location} reusable workflow inputs")
  end

  def check_reusable_mapping(parsed, node, approved, location)
    unless node.is_a?(Psych::Nodes::Mapping)
      add_node_error(parsed, node, "#{location} must be a mapping that exactly matches the approved policy")
      return
    end

    actual = {}
    valid = true
    mapping_pairs(node).each do |key, value|
      unless key.is_a?(Psych::Nodes::Scalar) && value.is_a?(Psych::Nodes::Scalar)
        add_node_error(parsed, value, "#{location} names and values must be static scalars")
        valid = false
        next
      end
      actual[key.value] = value.value
    end
    return if valid && actual == approved

    add_node_error(parsed, node, "#{location} must exactly match the approved policy")
  end

  def read_run_defaults(parsed, defaults, location)
    return {} unless defaults
    unless defaults.is_a?(Psych::Nodes::Mapping)
      add_node_error(parsed, defaults, "#{location} defaults must be a mapping")
      return {}
    end

    run = mapping_value(defaults, "run")
    return {} unless run
    unless run.is_a?(Psych::Nodes::Mapping)
      add_node_error(parsed, run, "#{location} defaults.run must be a mapping")
      return {}
    end

    %w[shell working-directory].each_with_object({}) do |name, values|
      value = mapping_value(run, name)
      next unless value

      values[name] = value
      if name == "shell"
        check_declared_shell(parsed, value, "#{location} defaults.run.shell")
      else
        check_working_directory(parsed, value, "#{location} defaults.run.working-directory")
      end
    end
  end

  def read_environment(parsed, environment, location, approved_environment: {})
    return [] unless environment
    unless environment.is_a?(Psych::Nodes::Mapping)
      add_node_error(parsed, environment, "#{location} env must be a mapping")
      return []
    end

    mapping_pairs(environment).each_with_object([]) do |(name, value), entries|
      unless name.is_a?(Psych::Nodes::Scalar) && ENVIRONMENT_NAME.match?(name.value)
        add_node_error(parsed, name, "#{location} environment variable name is not a static portable name")
        next
      end

      unless value.is_a?(Psych::Nodes::Scalar)
        add_node_error(parsed, value, "#{location} environment variable #{name.value.inspect} must have a scalar value")
        entries << [name.value, nil, name]
        next
      end

      step_approved = approved_environment.fetch(name.value, []).include?(value.value)
      if value.value.include?("${{") && !step_approved
        add_node_error(parsed, value, "#{location} environment variable #{name.value.inspect} must not use expressions")
      end

      approved = approved_environment[name.value] || APPROVED_RUN_ENVIRONMENT[name.value]
      unless approved&.include?(value.value)
        add_node_error(
          parsed,
          value,
          "#{location} environment variable #{name.value.inspect}=#{value.value.inspect} is outside the approved run environment policy"
        )
      end
      entries << [name.value, value.value, name]
    end
  end

  def merge_environment(parsed, scopes, runner_os)
    effective = {}
    scopes.each do |entries|
      local = {}
      entries.each do |name, value, node|
        identity = runner_os == "windows" ? name.tr("a-z", "A-Z") : name
        if local.key?(identity) && local.fetch(identity).first != name
          add_node_error(parsed, node, "Windows environment contains case-insensitive duplicate #{name.inspect}")
        end
        local[identity] = [name, value]
      end
      effective.merge!(local)
    end
    effective
  end

  def runner_os(parsed, runs_on, location, release_runner: nil)
    unless runs_on.is_a?(Psych::Nodes::Scalar) && !runs_on.value.include?("${{")
      add_node_error(parsed, runs_on || parsed.root, "#{location} runner OS cannot be determined from runs-on")
      return
    end

    os = APPROVED_RUNNER_OS[runs_on.value]
    return os if os
    # ubuntu-24.04-arm and macos-15 are approved only for the release jobs that use them.
    return RELEASE_ONLY_RUNNER_OS[runs_on.value] if runs_on.value == release_runner

    add_node_error(parsed, runs_on, "#{location} runner OS cannot be determined from runs-on #{runs_on.value.inspect}")
    nil
  end

  def check_declared_shell(parsed, shell, location)
    approved = shell.is_a?(Psych::Nodes::Scalar) && ["bash", "/bin/sh -eu {0}"].include?(shell.value)
    unless approved
      value = shell.is_a?(Psych::Nodes::Scalar) ? shell.value.inspect : shell.class.name
      add_node_error(parsed, shell, "#{location} uses unapproved shell #{value}")
    end
  end

  def check_effective_shell(parsed, run, shell, runner_os, container, location)
    check_declared_shell(parsed, shell, "#{location} shell") if shell

    if container
      add_node_error(parsed, run, "#{location} runs in a job container whose shell executable is outside the approved runner image")
      return
    end

    return if shell

    if runner_os == "windows"
      add_node_error(parsed, run, "#{location} uses the unapproved Windows default shell; set shell: bash")
    elsif runner_os.nil?
      add_node_error(parsed, run, "#{location} shell cannot be derived without a known runner OS")
    end
  end

  def check_working_directory(parsed, directory, location)
    unless directory.is_a?(Psych::Nodes::Scalar)
      add_node_error(parsed, directory, "#{location} working-directory must be a static scalar")
      return
    end

    value = directory.value
    unless APPROVED_WORKING_DIRECTORIES.include?(value)
      add_node_error(
        parsed,
        directory,
        "#{location} working-directory #{value.inspect} is outside the approved immutable repository directories"
      )
      return
    end

    safe = if @repository_directory
      @repository_directory.call(value)
    else
      path = value == "." ? @root : @root.join(value)
      stat = path.lstat
      stat.directory? && !stat.symlink?
    end
    add_node_error(parsed, directory, "#{location} working-directory #{value.inspect} is not a repository directory") unless safe
  rescue SystemCallError
    add_node_error(parsed, directory, "#{location} working-directory #{value.inspect} is not a repository directory")
  end

  # FUNDING.yml only configures the Sponsor button and nothing runs it. Hold it
  # to GitHub's documented shape so it can't carry anything else.
  FUNDING_FILE = ".github/FUNDING.yml"
  FUNDING_PLATFORMS = %w[
    buy_me_a_coffee community_bridge custom github issuehunt ko_fi liberapay
    open_collective otechie patreon polar thanks_dev tidelift
  ].freeze

  def check_funding(parsed)
    unless parsed.root.is_a?(Psych::Nodes::Mapping)
      add_node_error(parsed, parsed.root, "FUNDING.yml must be a mapping of funding platforms")
      return
    end

    mapping_pairs(parsed.root).each do |key, value|
      unless key.is_a?(Psych::Nodes::Scalar) && FUNDING_PLATFORMS.include?(key.value)
        add_node_error(parsed, key, "FUNDING.yml has an unsupported key")
        next
      end

      values = value.is_a?(Psych::Nodes::Sequence) ? value.children : [value]
      next if values.all? { |entry| entry.is_a?(Psych::Nodes::Scalar) }

      add_node_error(parsed, value, "FUNDING.yml #{key.value} must be a string or a list of strings")
    end
  end

  # secret_scanning.yml only lists paths secret scanning skips and nothing runs
  # it. Hold it to that one key so it can't carry anything else.
  SECRET_SCANNING_FILE = ".github/secret_scanning.yml"

  def check_secret_scanning(parsed)
    root = parsed.root
    pairs = root.is_a?(Psych::Nodes::Mapping) ? mapping_pairs(root).to_a : []
    unless pairs.length == 1 && pairs[0][0].is_a?(Psych::Nodes::Scalar) && pairs[0][0].value == "paths-ignore"
      add_node_error(parsed, root, "secret_scanning.yml must be a mapping with only paths-ignore")
      return
    end

    paths = pairs[0][1]
    return if paths.is_a?(Psych::Nodes::Sequence) && paths.children.all? { |entry| entry.is_a?(Psych::Nodes::Scalar) }

    add_node_error(parsed, paths, "secret_scanning.yml paths-ignore must be a list of strings")
  end

  def check_action_metadata(parsed, local_action_path = nil)
    root_properties = action_manifest_root_properties(parsed)
    check_local_action_inputs(parsed, root_properties)

    runs_pairs = root_properties.fetch("runs")
    unless runs_pairs.one? && runs_pairs.first.first.value == "runs" &&
           runs_pairs.first.last.is_a?(Psych::Nodes::Mapping)
      node = runs_pairs.empty? ? parsed.root : runs_pairs.first.last
      add_node_error(parsed, node, "action runs metadata must be exactly one lowercase mapping")
    end

    runs_pairs.each do |runs_key, runs|
      next unless runs.is_a?(Psych::Nodes::Mapping)

      using_pairs = mapping_pairs(runs).select do |key, _value|
        key.is_a?(Psych::Nodes::Scalar) && ascii_case_equal?(key.value, "using")
      end
      unless using_pairs.one? && using_pairs.first.first.value == "using" &&
             action_runtime_scalar?(using_pairs.first.last)
        add_node_error(
          parsed,
          runs,
          "action runs metadata must declare exactly one lowercase using entry with a non-block string scalar"
        )
      end

      using_pairs.each do |using_key, using|
        next unless action_runtime_scalar?(using)

        runtime = ascii_downcase(using.value)
        if runtime.nil?
          add_node_error(parsed, using, "action runs.using value must be ASCII")
          next
        end

        add_node_error(parsed, using, "local Docker actions are not allowed") if runtime == "docker"

        # Semantic dispatch follows the runner's case-insensitive runtime
        # matching even when the spelling above is rejected. A case error must
        # not hide executable traversal or composite step policy violations.
        supported = SUPPORTED_LOCAL_ACTION_RUNTIMES.include?(runtime)
        if supported && runs_pairs.one? && runs_key.value == "runs" &&
           using_pairs.one? && using_key.value == "using"
          if runtime.start_with?("node")
            check_node_action_executables(parsed, runs, local_action_path)
          elsif runtime == "composite"
            check_composite_action_steps(parsed, runs)
          end
        end

        unless supported
          add_node_error(
            parsed,
            using,
            "action runs.using selects an unsupported runtime; allowed values are " \
            "#{SUPPORTED_LOCAL_ACTION_RUNTIMES.join(', ')}"
          )
          next
        end

        if using.value != runtime
          add_node_error(
            parsed,
            using,
            "action runs.using value #{using.value.inspect} must use canonical lowercase #{runtime.inspect}"
          )
        end
      end
    end
  end

  def action_runtime_scalar?(node)
    node.is_a?(Psych::Nodes::Scalar) &&
      ACTION_RUNTIME_SCALAR_STYLES.include?(node.style) &&
      node.anchor.nil? && node.tag.nil? && yaml_string_scalar?(node)
  end

  def check_composite_action_steps(parsed, runs)
    steps = mapping_value(runs, "steps")
    return unless steps.is_a?(Psych::Nodes::Sequence)

    # check_common records every local-looking uses key so hidden references
    # fail closed. Keep the execution graph narrower: only uses entries in a
    # valid composite runs.steps sequence can create action dependencies.
    steps.children.each_with_index do |step, index|
      next unless step.is_a?(Psych::Nodes::Mapping)

      uses = mapping_value(step, "uses")
      if uses.is_a?(Psych::Nodes::Scalar) && uses.value.start_with?("$/")
        path = self_repository_action_path(uses.value)
        if path
          @local_action_dependencies << LocalActionDependency.new(
            path: path,
            label: parsed.label,
            line: uses.start_line + 1
          )
        end
      end

      location = "composite action step #{index + 1}"
      read_environment(parsed, mapping_value(step, "env"), location)
      run = mapping_value(step, "run")
      next unless run

      shell = mapping_value(step, "shell")
      if shell
        check_declared_shell(parsed, shell, "#{location} shell")
      else
        add_node_error(parsed, run, "#{location} must declare shell: bash")
      end
      working_directory = mapping_value(step, "working-directory")
      check_working_directory(parsed, working_directory, location) if working_directory
      add_node_error(parsed, run, "#{location} run inherits caller environment that this policy cannot derive")
    end
  end

  def check_node_action_executables(parsed, runs, local_action_path)
    executable_fields = %w[main pre post]
    fields = Hash.new { |entries, name| entries[name] = [] }

    mapping_pairs(runs).each do |key, value|
      next unless key.is_a?(Psych::Nodes::Scalar)

      identity = ascii_downcase(key.value)
      next unless identity
      next unless executable_fields.include?(identity)

      if key.value != identity
        add_node_error(parsed, key, "Node action executable field #{key.value.inspect} has ambiguous case; use #{identity.inspect}")
        next
      end
      fields[identity] << [key, value]
    end

    executable_fields.each do |field|
      entries = fields[field]
      if entries.empty?
        add_node_error(parsed, runs, "Node action must declare #{field}") if field == "main"
        next
      end
      if entries.length > 1
        entries.drop(1).each do |key, _value|
          add_node_error(parsed, key, "Node action executable field #{field.inspect} is duplicated")
        end
      end

      entries.each do |_key, value|
        unless value.is_a?(Psych::Nodes::Scalar) && yaml_string_scalar?(value)
          add_node_error(parsed, value, "Node action #{field} must be a normalized relative path")
          next
        end

        relative_path = normalized_node_executable_path(value.value)
        unless relative_path
          add_node_error(
            parsed,
            value,
            "Node action #{field} is not a strictly normalized contained relative path: #{value.value.inspect}"
          )
          next
        end

        next unless local_action_path

        @local_node_executables << LocalNodeExecutable.new(
          action_path: local_action_path,
          relative_path: relative_path,
          field: field,
          label: parsed.label,
          line: value.start_line + 1
        )
      end
    end
  end

  def normalized_node_executable_path(path)
    return unless path.ascii_only?
    return if path.empty? || path.start_with?("/") || path.end_with?("/")

    segments = path.split("/", -1)
    return unless segments.all? { |segment| safe_action_path_segment?(segment) }

    normalized = segments.join("/")
    normalized if normalized == path
  end

  def yaml_string_scalar?(scalar)
    return true unless scalar.plain

    loader = Psych::ClassLoader::Restricted.new([], [])
    Psych::ScalarScanner.new(loader).tokenize(scalar.value).is_a?(String)
  rescue Psych::DisallowedClass
    false
  end

  def check_workflow_trigger_policy(parsed, root)
    on_pairs = mapping_pairs(root).select do |key, _value|
      key.is_a?(Psych::Nodes::Scalar) && key.value == "on"
    end
    trigger = on_pairs.one? ? on_pairs.first.last : nil
    release = parsed.label == RELEASE_WORKFLOW
    policies = release ? [RELEASE_TRIGGER_POLICY] : TRIGGER_POLICIES
    return if on_pairs.one? && policies.any? { |policy| yaml_node_matches_policy?(trigger, policy) }

    names = workflow_trigger_names(trigger)
    diagnostic = names.empty? ? "" : "uses #{names.join(' or ')}; "
    if release
      add_error("#{parsed.label} #{diagnostic}workflow trigger must be exactly push with tags: [\"v*\"]")
      return
    end

    add_error(
      "#{parsed.label} #{diagnostic}workflow trigger must be exactly push with branches: [main], " \
      "optionally with pull_request with branches: [main]"
    )
  end

  def yaml_node_matches_policy?(node, policy)
    case policy
    when Hash
      return false unless node.is_a?(Psych::Nodes::Mapping)

      pairs = mapping_pairs(node).to_a
      return false unless pairs.length == policy.length

      policy.all? do |name, expected|
        matches = pairs.select do |key, _value|
          key.is_a?(Psych::Nodes::Scalar) && key.value == name
        end
        matches.one? && yaml_node_matches_policy?(matches.first.last, expected)
      end
    when Array
      node.is_a?(Psych::Nodes::Sequence) &&
        node.children.length == policy.length &&
        node.children.zip(policy).all? { |child, expected| yaml_node_matches_policy?(child, expected) }
    when String
      node.is_a?(Psych::Nodes::Scalar) && node.value == policy
    else
      false
    end
  end

  def workflow_trigger_names(node)
    case node
    when Psych::Nodes::Mapping
      mapping_pairs(node).each_with_object([]) do |(key, _value), names|
        names << key.value if key.is_a?(Psych::Nodes::Scalar)
      end
    when Psych::Nodes::Sequence
      node.children.each_with_object([]) do |item, names|
        names << item.value.strip if item.is_a?(Psych::Nodes::Scalar)
      end
    when Psych::Nodes::Scalar
      [node.value.strip].reject(&:empty?)
    else
      []
    end
  end

  def check_top_level_permissions(parsed, node)
    check_permissions(parsed, node, "top-level")
    return unless node.is_a?(Psych::Nodes::Mapping)

    scopes = mapping_pairs(node).each_with_object([]) do |(key, value), entries|
      if key.is_a?(Psych::Nodes::Scalar) && value.is_a?(Psych::Nodes::Scalar)
        entries << [key.value, value.value]
      end
    end
    return if scopes == TOP_LEVEL_PERMISSIONS.to_a

    add_node_error(parsed, node, "top-level permissions must contain only contents: read")
  end

  def check_permissions(parsed, node, location)
    if node.is_a?(Psych::Nodes::Scalar)
      value = node.value.strip
      if %w[read-all write-all].include?(value)
        add_node_error(parsed, node, "#{location} permissions must not use #{value}")
      else
        add_node_error(parsed, node, "#{location} permissions must be a mapping, not #{value.inspect}")
      end
      return
    end

    unless node.is_a?(Psych::Nodes::Mapping)
      add_node_error(parsed, node, "#{location} permissions must be a mapping")
      return
    end

    mapping_pairs(node).each do |key, value|
      next unless key.is_a?(Psych::Nodes::Scalar)

      unless value.is_a?(Psych::Nodes::Scalar) && %w[read write none].include?(value.value)
        add_node_error(parsed, value, "#{location} permission #{key.value.inspect} must be read, write, or none")
        next
      end
    end
  end

  def check_job_permissions(parsed, node, location)
    if node.is_a?(Psych::Nodes::Scalar)
      value = node.value.strip
      if %w[read-all write-all].include?(value)
        add_node_error(parsed, node, "#{location} permissions must not use #{value}")
      else
        add_node_error(parsed, node, "#{location} permissions must be a mapping, not #{value.inspect}")
      end
      return
    end

    unless node.is_a?(Psych::Nodes::Mapping)
      add_node_error(parsed, node, "#{location} permissions must be a mapping")
      return
    end

    mapping_pairs(node).each do |key, value|
      next unless key.is_a?(Psych::Nodes::Scalar)

      allowed_value = TOP_LEVEL_PERMISSIONS[key.value]
      unless allowed_value
        add_node_error(parsed, key, "#{location} permission scope #{key.value.inspect} is outside the top-level policy")
      end

      unless value.is_a?(Psych::Nodes::Scalar) && PERMISSION_LEVELS.key?(value.value)
        add_node_error(parsed, value, "#{location} permission #{key.value.inspect} must be read, write, or none")
        next
      end

      next unless allowed_value
      next if PERMISSION_LEVELS.fetch(value.value) <= PERMISSION_LEVELS.fetch(allowed_value)

      add_node_error(
        parsed,
        value,
        "#{location} permission #{key.value}: #{value.value} exceeds top-level #{key.value}: #{allowed_value}"
      )
    end
  end

  def check_uses(parsed, key, value)
    unless value.is_a?(Psych::Nodes::Scalar)
      add_node_error(parsed, value, "uses must be a scalar")
      return
    end

    reference = value.value
    if reference.start_with?("./", ".\\")
      add_node_error(parsed, value, "workspace-relative local actions are not allowed; use a normalized $/ reference")
      return
    end

    if reference.start_with?("$/")
      path = self_repository_action_path(reference)
      unless path
        add_node_error(parsed, value, "self-repository action reference is not strictly normalized: #{reference.inspect}")
        return
      end

      @budget.consume(:local_action_references)
      @local_action_references << LocalActionReference.new(
        path: path,
        label: parsed.label,
        line: value.start_line + 1
      )
      return
    end

    if reference.start_with?("docker://")
      image = reference.delete_prefix("docker://")
      unless SHA_256_IMAGE.match?(image)
        add_node_error(parsed, value, "docker action must use an immutable sha256 digest: #{reference}")
        return
      end
      unless APPROVED_DOCKER_ACTIONS.key?(image)
        add_node_error(parsed, value, "docker action is not approved: #{reference}")
      end
      return
    end

    action = remote_action_reference(reference)
    unless action
      add_node_error(parsed, value, "unsupported uses reference: #{reference.inspect}")
      return
    end

    unless SHA_40.match?(action.ref)
      add_node_error(parsed, value, "action reference must be a full commit SHA: #{reference}")
      return
    end

    policy = APPROVED_ACTIONS[action.canonical_identity]
    unless policy
      add_node_error(parsed, value, "action identity is not approved: #{action.canonical_identity}")
      return
    end

    unless action.ref == policy.sha
      add_node_error(
        parsed,
        value,
        "#{action.canonical_identity} must use approved commit SHA #{policy.sha}"
      )
      return
    end

    if policy.workflows && !policy.workflows.include?(parsed.label)
      add_node_error(
        parsed,
        value,
        "#{action.canonical_identity} is approved only in #{policy.workflows.join(', ')}"
      )
      return
    end

    annotations = version_annotations(parsed, key, value)
    if annotations.empty?
      add_node_error(parsed, value, "pinned action needs an adjacent version comment")
    elsif annotations != [policy.annotation]
      add_node_error(
        parsed,
        value,
        "#{action.canonical_identity} version annotation must be exactly #{policy.annotation.inspect}"
      )
    end
  end

  def check_approved_action_step(parsed, mapping)
    uses = mapping_value(mapping, "uses")
    return unless uses.is_a?(Psych::Nodes::Scalar)

    if uses.value.start_with?("$/")
      check_approved_local_action_step(parsed, mapping, uses)
      return
    end

    action = remote_action_reference(uses.value)
    return unless action

    identity = action.canonical_identity
    policy = APPROVED_ACTIONS[identity]
    return unless policy

    mapping_pairs(mapping).each do |key, _value|
      next unless key.is_a?(Psych::Nodes::Scalar)
      next if policy.step_keys.include?(key.value)

      add_node_error(parsed, key, "#{identity} step contains unsupported key #{key.value.inspect}")
    end

    with = mapping_value(mapping, "with")
    if policy.inputs.empty?
      return unless with

      add_node_error(parsed, with, "#{identity} does not allow a with mapping")
      return
    end

    unless with.is_a?(Psych::Nodes::Mapping)
      add_required_action_inputs_error(parsed, uses, identity, policy)
      return
    end

    mapping_pairs(with).each do |key, _value|
      next if key.is_a?(Psych::Nodes::Scalar) && policy.inputs.key?(key.value)

      name = key.is_a?(Psych::Nodes::Scalar) ? key.value.inspect : "a non-scalar name"
      add_node_error(parsed, key, "#{identity} input #{name} is not allowed")
    end

    valid = policy.inputs.all? do |name, input_policy|
      input = mapping_value(with, name)
      next true if input.nil? && input_policy.optional
      unless input.is_a?(Psych::Nodes::Scalar)
        next false
      end

      if input.value.include?("${{")
        if input_policy.expression_values.include?(input.value)
          true
        else
          add_node_error(parsed, input, "#{identity} input #{name.inspect} uses an unapproved expression")
          false
        end
      else
        input_policy.literal_values.include?(input.value)
      end
    end

    add_required_action_inputs_error(parsed, uses, identity, policy) unless valid
  end

  def check_approved_local_action_step(parsed, mapping, uses)
    path = self_repository_action_path(uses.value)
    return unless path

    identity = path.empty? ? "$/" : "$/#{path}"
    policy = @local_action_policies[path]
    unless policy
      add_node_error(parsed, uses, "local action #{identity} is not approved")
      return
    end

    mapping_pairs(mapping).each do |key, _value|
      next unless key.is_a?(Psych::Nodes::Scalar)
      next if policy.step_keys.include?(key.value)

      add_node_error(parsed, key, "local action #{identity} step contains unsupported key #{key.value.inspect}")
    end

    with = mapping_value(mapping, "with")
    if policy.inputs.empty?
      add_node_error(parsed, with, "local action #{identity} does not allow a with mapping") if with
      return
    end

    policy_inputs = canonical_local_action_input_policies(parsed, uses, identity, policy)
    supplied_inputs = []
    # The runner fills every omitted action input from its manifest, using an
    # empty string when no default exists. Keep the invocation until the
    # committed manifest is available, including for recursive composites.
    unless with
      record_local_action_invocation(parsed, uses, path, supplied_inputs)
      return
    end

    unless with.is_a?(Psych::Nodes::Mapping)
      add_node_error(parsed, with, "local action #{identity} with must be a mapping")
      record_local_action_invocation(parsed, uses, path, supplied_inputs)
      return
    end

    seen = {}
    mapping_pairs(with).each do |key, value|
      canonical_name = if key.is_a?(Psych::Nodes::Scalar) && yaml_string_scalar?(key)
                         canonical_local_action_input_name(key.value)
                       end
      unless canonical_name && policy_inputs.key?(canonical_name)
        name = key.is_a?(Psych::Nodes::Scalar) ? key.value.inspect : "a non-scalar name"
        add_node_error(parsed, key, "local action #{identity} input #{name} is not allowed")
        next
      end

      if seen.key?(canonical_name)
        add_node_error(
          parsed,
          key,
          "local action #{identity} with contains case-insensitive duplicate input #{key.value.inspect}"
        )
        next
      end

      seen[canonical_name] = true
      policy_name, input_policy = policy_inputs.fetch(canonical_name)
      supplied_inputs << policy_name
      check_local_action_input_value(parsed, value, identity, policy_name, input_policy)
    end
    record_local_action_invocation(parsed, uses, path, supplied_inputs)
  end

  def check_local_action_input_value(parsed, value, identity, name, policy, context: "input", allow_expressions: true)
    unless value.is_a?(Psych::Nodes::Scalar) && yaml_string_scalar?(value)
      add_node_error(parsed, value, "local action #{identity} #{context} #{name.inspect} must be a string scalar")
      return
    end

    approved = if value.value.include?("${{")
                 allow_expressions && policy.expression_values.include?(value.value)
               else
                 policy.literal_values.include?(value.value)
               end
    return if approved

    kind = value.value.include?("${{") ? "expression" : "value"
    add_node_error(
      parsed,
      value,
      "local action #{identity} #{context} #{name.inspect} uses unapproved #{kind} #{value.value.inspect}"
    )
  end

  def check_local_action_inputs(parsed, root_properties)
    action = referenced_local_action_for_manifest(parsed.label)
    return unless action

    identity = action.empty? ? "$/" : "$/#{action}"
    policy = @local_action_policies[action]
    return unless policy

    input_sections = root_properties.fetch("inputs")
    if input_sections.empty?
      unless policy.inputs.empty?
        add_node_error(parsed, parsed.root, "local action #{identity} policy permits inputs absent from its manifest")
      end
      return
    end
    unless input_sections.one?
      add_node_error(
        parsed,
        input_sections.drop(1).first.first,
        "local action #{identity} manifest contains case-insensitive duplicate inputs sections"
      )
      return
    end

    inputs = input_sections.first.last
    unless inputs.is_a?(Psych::Nodes::Mapping)
      add_node_error(parsed, inputs, "local action #{identity} inputs must be a mapping")
      return
    end

    policy_inputs = canonical_local_action_input_policies(parsed, inputs, identity, policy)
    declared = []
    defaults = {}
    seen = {}
    mapping_pairs(inputs).each do |key, metadata|
      canonical_name = if key.is_a?(Psych::Nodes::Scalar) && yaml_string_scalar?(key)
                         canonical_local_action_input_name(key.value)
                       end
      unless canonical_name && policy_inputs.key?(canonical_name)
        name = key.is_a?(Psych::Nodes::Scalar) ? key.value.inspect : "a non-scalar name"
        add_node_error(parsed, key, "local action #{identity} manifest input #{name} is not allowed")
        next
      end

      if seen.key?(canonical_name)
        add_node_error(
          parsed,
          key,
          "local action #{identity} manifest contains case-insensitive duplicate input #{key.value.inspect}"
        )
        next
      end

      seen[canonical_name] = true
      policy_name, input_policy = policy_inputs.fetch(canonical_name)
      declared << policy_name
      unless metadata.is_a?(Psych::Nodes::Mapping)
        add_node_error(parsed, metadata, "local action #{identity} manifest input #{key.value.inspect} must be a mapping")
        next
      end

      metadata_fields = {}
      mapping_pairs(metadata).each do |metadata_key, metadata_value|
        next unless metadata_key.is_a?(Psych::Nodes::Scalar)

        # ActionManifestManager compares input metadata names without regard
        # to ASCII case. Keep that behavior without Unicode case folding, and
        # reject non-ASCII spellings rather than interpreting confusables.
        field = ascii_downcase(metadata_key.value)
        unless field
          add_node_error(
            parsed,
            metadata_key,
            "local action #{identity} manifest input #{policy_name.inspect} metadata key " \
            "#{metadata_key.value.inspect} must be ASCII"
          )
          next
        end
        if metadata_fields.key?(field)
          add_node_error(
            parsed,
            metadata_key,
            "local action #{identity} manifest input #{policy_name.inspect} contains " \
            "case-insensitive duplicate metadata key #{metadata_key.value.inspect}"
          )
          next
        end
        metadata_fields[field] = [metadata_key, metadata_value]
      end

      default = metadata_fields["default"]&.last
      next unless default

      defaults[policy_name] = default

      check_local_action_input_value(
        parsed,
        default,
        identity,
        policy_name,
        input_policy,
        context: "input default",
        allow_expressions: false
      )
    end

    missing = policy.inputs.keys - declared
    unless missing.empty?
      add_node_error(
        parsed,
        inputs,
        "local action #{identity} policy permits undeclared manifest inputs #{missing.map(&:inspect).join(', ')}"
      )
    end

    @local_action_input_manifests[action] = {
      declared: declared.freeze,
      defaults: defaults.keys.freeze,
      identity: identity,
      policy: policy
    }.freeze
    @local_action_invocations.each { |invocation| resolve_local_action_omissions(invocation) }
  end

  def canonical_local_action_input_policies(parsed, node, identity, policy)
    policy.inputs.each_with_object({}) do |(name, input_policy), inputs|
      canonical_name = canonical_local_action_input_name(name)
      unless canonical_name
        add_node_error(parsed, node, "local action #{identity} policy input name #{name.inspect} is invalid")
        next
      end
      if inputs.key?(canonical_name)
        add_node_error(
          parsed,
          node,
          "local action #{identity} policy contains case-insensitive duplicate input name #{name.inspect}"
        )
        next
      end
      inputs[canonical_name] = [name, input_policy]
    end
  end

  def canonical_local_action_input_name(name)
    return unless name.is_a?(String) && /\A[A-Za-z_][A-Za-z0-9_-]*\z/.match?(name)

    ascii_downcase(name)
  end

  def action_manifest_root_properties(parsed)
    properties = ACTION_MANIFEST_ROOT_PROPERTIES.to_h { |name| [name, []] }

    mapping_pairs(parsed.root).each do |key, value|
      next unless key.is_a?(Psych::Nodes::Scalar)

      unless yaml_string_scalar?(key)
        add_node_error(parsed, key, "action manifest root property names must be string scalars")
        next
      end

      name = key.value
      canonical_name = ascii_downcase(name)
      unless canonical_name
        add_node_error(parsed, key, "action manifest root property name #{name.inspect} must be ASCII")
        next
      end

      if ACTION_MANIFEST_ROOT_PROPERTIES.include?(canonical_name) && name != canonical_name
        add_node_error(
          parsed,
          key,
          "action manifest root property #{name.inspect} is ignored by the runner; use exact lowercase #{canonical_name.inspect}"
        )
        next
      end

      properties.fetch(name) << [key, value] if properties.key?(name)
    end

    properties
  end

  def ascii_case_equal?(left, right)
    left_folded = ascii_downcase(left)
    right_folded = ascii_downcase(right)
    left_folded && right_folded && left_folded == right_folded
  end

  def ascii_downcase(value)
    return unless value.is_a?(String) && value.ascii_only?

    value.tr("A-Z", "a-z")
  end

  def record_local_action_invocation(parsed, uses, path, input_names)
    invocation = LocalActionInvocation.new(
      path: path,
      label: parsed.label,
      line: uses.start_line + 1,
      input_names: input_names.freeze,
      resolved: false
    )
    @local_action_invocations << invocation
    resolve_local_action_omissions(invocation)
  end

  def resolve_local_action_omissions(invocation)
    return if invocation.resolved

    manifest = @local_action_input_manifests[invocation.path]
    return unless manifest

    invocation.resolved = true
    manifest.fetch(:declared).each do |name|
      next if invocation.input_names.include?(name) || manifest.fetch(:defaults).include?(name)

      input_policy = manifest.fetch(:policy).inputs.fetch(name)
      next if input_policy.literal_values.include?("")

      add_error(
        "#{invocation.label}:#{invocation.line} local action #{manifest.fetch(:identity)} " \
        "omitted input #{name.inspect} resolves to unapproved value \"\""
      )
    end
  end

  def referenced_local_action_for_manifest(label)
    manifest = %r{\A(.+?)/(?:action\.ya?ml)\z}.match(label)
    path = manifest ? manifest[1] : ("" if %w[action.yml action.yaml].include?(label))
    return unless path
    return path if @local_action_references.any? { |reference| reference.path == path }
  end

  def check_local_action_job_environment(parsed, job, steps, location)
    local_actions = steps.children.each_with_object([]) do |step, actions|
      next unless step.is_a?(Psych::Nodes::Mapping)

      uses = mapping_value(step, "uses")
      next unless uses.is_a?(Psych::Nodes::Scalar) && uses.value.start_with?("$/")

      path = self_repository_action_path(uses.value)
      actions << [path, @local_action_policies[path]] if path
    end
    return if local_actions.empty?

    environment = mapping_value(job, "environment")
    return unless environment

    unless environment.is_a?(Psych::Nodes::Scalar) && !environment.value.include?("${{")
      add_node_error(parsed, environment, "#{location} with local actions must use a statically approved environment")
      return
    end

    local_actions.each do |path, policy|
      next if policy&.job_environments&.include?(environment.value)

      identity = path.empty? ? "$/" : "$/#{path}"
      add_node_error(
        parsed,
        environment,
        "#{location} environment #{environment.value.inspect} is not approved for local action #{identity}"
      )
    end
  end

  def add_required_action_inputs_error(parsed, node, identity, policy)
    if identity == "actions/checkout"
      add_node_error(parsed, node, "actions/checkout must set persist-credentials: false and at most fetch-depth: 0")
      return
    end

    summary = policy.inputs.map do |name, input_policy|
      value = input_policy.literal_values.first || input_policy.expression_values.first
      "#{name}: #{value.inspect}"
    end.join(", ")
    add_node_error(parsed, node, "#{identity} must set exactly #{summary}")
  end

  def self_repository_action_path(reference)
    path = reference.delete_prefix("$/")
    return "" if path.empty?

    # The runner accepts $// and removes every leading slash. Reject those
    # aliases, along with path forms whose meaning changes across filesystems.
    segments = path.split("/", -1)
    return unless segments.all? { |segment| safe_action_path_segment?(segment) }

    segments.join("/")
  end

  def check_checkout_sequence(parsed, steps)
    return unless steps.is_a?(Psych::Nodes::Sequence)

    checkout_indexes = []
    steps.children.each_with_index do |step, index|
      next unless step.is_a?(Psych::Nodes::Mapping)

      uses = mapping_value(step, "uses")
      next unless uses.is_a?(Psych::Nodes::Scalar)

      action = remote_action_reference(uses.value)
      checkout_indexes << index if action&.canonical_identity == "actions/checkout"
    end
    return if checkout_indexes.empty?

    if checkout_indexes.length > 1
      add_node_error(parsed, steps, "a step sequence must not run actions/checkout more than once")
    end
    unless checkout_indexes.first.zero?
      add_node_error(parsed, steps.children.fetch(checkout_indexes.first), "actions/checkout must be the first step in its step sequence")
    end
  end

  def version_annotations(parsed, key, value)
    annotations = []
    previous_line = key.start_line - 1
    if previous_line >= 0
      current_indent = parsed.lines.fetch(key.start_line, "")[/\A */].length
      text = parsed.lines.fetch(previous_line, "").delete_suffix("\n").delete_suffix("\r")
      match = /\A( *)#(.*)\z/.match(text)
      if match && match[1].length == current_indent && version_annotation_text?(match[2])
        annotations << match[2].strip
      end
    end

    line_positions = [[key.start_line, 0], [value.start_line, 0]]
    line_positions << [value.end_line, value.end_column] unless BLOCK_SCALAR_STYLES.include?(value.style)
    line_positions.group_by(&:first).each do |line_number, positions|
      start_column = positions.map(&:last).min
      comment = yaml_comment(parsed.lines.fetch(line_number, ""), start_column)
      annotations << comment.strip if comment && version_annotation_text?(comment)
    end
    annotations
  end

  def version_annotation_text?(text)
    ACTION_VERSION_ANNOTATION.match?(text.strip)
  end

  def yaml_comment(line, start_column = 0)
    single_quoted = false
    double_quoted = false
    escaped = false
    index = start_column

    while index < line.length
      character = line[index]
      if double_quoted
        if escaped
          escaped = false
        elsif character == "\\"
          escaped = true
        elsif character == '"'
          double_quoted = false
        end
      elsif single_quoted
        if character == "'" && line[index + 1] == "'"
          index += 1
        elsif character == "'"
          single_quoted = false
        end
      elsif character == '"'
        double_quoted = true
      elsif character == "'"
        single_quoted = true
      elsif character == "#"
        return line[(index + 1)..]
      end
      index += 1
    end

    nil
  end

  def check_container_image(parsed, value)
    unless value.is_a?(Psych::Nodes::Scalar)
      add_node_error(parsed, value, "container image must be a scalar")
      return
    end

    image = value.value.strip
    return if image == "Dockerfile" || image.start_with?("./")
    if SHA_256_IMAGE.match?(image)
      return if APPROVED_CONTAINER_IMAGES.include?(image)

      add_node_error(parsed, value, "container image is not approved: #{image}")
      return
    end

    add_node_error(parsed, value, "container image must use an immutable sha256 digest: #{image}")
  end

  def check_runtime_version(parsed, mapping)
    uses = mapping_value(mapping, "uses")
    return unless uses.is_a?(Psych::Nodes::Scalar)

    action = remote_action_reference(uses.value)
    setting = RUNTIME_VERSION_RULES[action&.canonical_identity]
    return unless setting

    with = mapping_value(mapping, "with")
    version = with.is_a?(Psych::Nodes::Mapping) ? mapping_value(with, setting[0]) : nil
    return if version.is_a?(Psych::Nodes::Scalar) && EXACT_VERSION.match?(version.value.strip)

    add_node_error(parsed, uses, "must pin #{setting[1]} to an exact major.minor.patch version")
  end

  def remote_action_reference(reference)
    match = REMOTE_ACTION.match(reference)
    return unless match

    owner = match[1]
    repository = match[2]
    return unless GITHUB_OWNER.match?(owner) && GITHUB_REPOSITORY.match?(repository)

    path = match[3]
    path_segments = path.empty? ? [] : path.delete_prefix("/").split("/", -1)
    return unless path_segments.all? { |segment| safe_action_path_segment?(segment) }

    RemoteActionReference.new(
      owner: owner,
      repository: repository,
      path: path_segments.empty? ? nil : path_segments.join("/"),
      ref: match[4]
    )
  end

  def safe_action_path_segment?(segment)
    # The runner splits remote uses values on both slash forms, drops empty
    # segments, and gives the remaining path to the host filesystem. Keep one
    # portable spelling for each identity instead of inheriting those aliases.
    return false unless ACTION_PATH_SEGMENT.match?(segment)
    return false if segment == "." || segment == ".." || segment.end_with?(".")
    return false if WINDOWS_RESERVED_PATH_SEGMENT.match?(segment)

    true
  end

  def check_run_command(parsed, value)
    # `defaults.run` is a mapping. Only scalar `run` values execute commands.
    return unless value.is_a?(Psych::Nodes::Scalar)
    # This literal is paired with the exact PostgreSQL service and PGPASSWORD
    # step policies below. No other psql command is accepted by the scanner.
    return if value.value == POSTGRES_BOOTSTRAP_COMMAND

    commands = if parsed.label == RELEASE_WORKFLOW
      RunCommandScanner::RELEASE_WORKFLOW_COMMANDS
    else
      RunCommandScanner::APPROVED_WORKFLOW_COMMANDS
    end
    RunCommandScanner.new(SHA_256_IMAGE, APPROVED_CONTAINER_IMAGES, commands).scan(value.value).each do |message|
      add_node_error(parsed, value, message)
    end
  end

  def check_environment(parsed, node)
    return unless node.is_a?(Psych::Nodes::Mapping)

    mapping_pairs(node).each do |key, _value|
      next unless key.is_a?(Psych::Nodes::Scalar)

      name = key.value
      canonical_name = name.upcase
      next unless EXECUTABLE_REDIRECTING_ENVIRONMENT.include?(canonical_name) ||
                  CONTAINER_ENVIRONMENT_PREFIXES.any? { |prefix| canonical_name.start_with?(prefix) }

      add_node_error(parsed, key, "environment variable #{name.inspect} can redirect executable or container helper discovery")
    end
  end

  def each_mapping(root)
    stack = [root]
    until stack.empty?
      node = stack.pop
      yield node if node.is_a?(Psych::Nodes::Mapping)

      children = node.respond_to?(:children) ? node.children : nil
      children.reverse_each { |child| stack << child } if children
    end
  end

  def mapping_pairs(mapping)
    mapping.children.each_slice(2)
  end

  def mapping_value(mapping, name)
    pair = mapping_pairs(mapping).find { |key, _| key.is_a?(Psych::Nodes::Scalar) && key.value == name }
    pair&.last
  end

  def add_node_error(parsed, node, message)
    line = node.respond_to?(:start_line) && node.start_line ? node.start_line + 1 : 1
    add_error("#{parsed.label}:#{line} #{message}")
  end

  def add_error(message)
    @budget.consume(:errors)
    @errors << message
  end
end

# Parse workflow and local-action blobs from an immutable commit, and require
# the index and descriptor-pinned worktree to agree with HEAD.
class RepositoryWorkflowSecurityChecker
  GIT = "/usr/bin/git"
  GIT_PATHSPEC = ":(literal).github"
  SAFE_ENV = {
    "GIT_CONFIG_NOSYSTEM" => "1",
    "GIT_CONFIG_GLOBAL" => "/dev/null",
    "GIT_OPTIONAL_LOCKS" => "0",
    "GIT_NO_REPLACE_OBJECTS" => "1",
    "GIT_NO_LAZY_FETCH" => "1",
    "GIT_TERMINAL_PROMPT" => "0",
    "LANG" => "C",
    "LC_ALL" => "C",
    "PATH" => "/usr/bin:/bin"
  }.freeze
  GIT_CONFIG = [
    "-c", "core.attributesFile=/dev/null",
    "-c", "core.fsmonitor=false",
    "-c", "core.hooksPath=/dev/null",
    "-c", "core.preloadIndex=false",
    "-c", "core.untrackedCache=false",
    "-c", "diff.external=",
    "-c", "diff.trustExitCode=false"
  ].freeze

  class BatchGitObjectReader
    class Error < StandardError; end

    HEADER_LIMIT = 512

    def initialize(command, budget)
      @budget = budget
      @budget.consume(:subprocesses)
      @budget.observe(:git_processes, 1)
      stdin_read, @stdin = IO.pipe
      @stdout, stdout_write = IO.pipe
      @stderr, stderr_write = IO.pipe
      [stdin_read, @stdin, @stdout, stdout_write, @stderr, stderr_write].each(&:binmode)
      @pid = Process.spawn(
        SAFE_ENV,
        *command,
        unsetenv_others: true,
        in: stdin_read,
        out: stdout_write,
        err: stderr_write,
        **BoundedGitCommand.spawn_options(@budget)
      )
      stdin_read.close
      stdout_write.close
      stderr_write.close
      @buffer = +"".b
      @stderr_buffer = +"".b
      @blob_info = {}
      @tree_contents = {}
      @closed = false
    rescue SystemCallError => error
      stdin_read&.close unless stdin_read&.closed?
      stdout_write&.close unless stdout_write&.closed?
      stderr_write&.close unless stderr_write&.closed?
      BoundedGitCommand.terminate_process_group(@pid) if @pid
      raise Error, "could not start bounded git cat-file: #{error.message}"
    end

    def read_blob(object)
      object_id, type, size = blob_info(object)
      return [size, +"".b] if size > WorkflowSecurityChecker::MAX_SOURCE_BYTES

      write_command("contents #{object}\n")
      content_id, content_type, content_size = parse_header(read_line)
      unless [content_id, content_type, content_size] == [object_id, type, size]
        raise Error, "Git returned inconsistent metadata for object #{object.inspect}"
      end
      content = read_exact(size)
      terminator = read_exact(1)
      raise Error, "Git returned an unterminated object #{object.inspect}" unless terminator == "\n"

      [size, content]
    end

    def blob_size(object)
      if @blob_info.key?(object)
        size = @blob_info.fetch(object).last
        @budget.consume(:git_object_reads)
        @budget.consume(:git_object_bytes, size)
        return size
      end

      blob_info(object).last
    end

    def read_tree(object)
      return @tree_contents.fetch(object) if @tree_contents.key?(object)

      @budget.consume(:git_object_reads)
      info = request_info(object)
      raise Error, "Git object #{object.inspect} is missing" unless info

      object_id, type, size = info
      raise Error, "Git object #{object.inspect} has type #{type.inspect}, expected tree" unless type == "tree"

      @budget.observe(:git_object_size, size)
      @budget.consume(:git_object_bytes, size)
      write_command("contents #{object}\n")
      content_id, content_type, content_size = parse_header(read_line)
      unless [content_id, content_type, content_size] == [object_id, type, size]
        raise Error, "Git returned inconsistent metadata for object #{object.inspect}"
      end
      contents = read_exact(size)
      terminator = read_exact(1)
      raise Error, "Git returned an unterminated object #{object.inspect}" unless terminator == "\n"

      @tree_contents[object] = contents
    end

    def object_type(object)
      @budget.consume(:git_object_reads)
      info = request_info(object)
      info && info[1]
    end

    def close
      return if @closed

      @closed = true
      @stdin.close unless @stdin.closed?
      wait_for_exit
    rescue IOError, SystemCallError
      nil
    ensure
      @stdout&.close unless @stdout&.closed?
      @stderr&.close unless @stderr&.closed?
    end

    private

    def blob_info(object)
      return @blob_info.fetch(object) if @blob_info.key?(object)

      @budget.consume(:git_object_reads)
      info = request_info(object)
      raise Error, "Git object #{object.inspect} is missing" unless info

      object_id, type, size = info
      raise Error, "Git object #{object.inspect} has type #{type.inspect}, expected blob" unless type == "blob"

      @budget.consume(:git_object_bytes, size)
      @blob_info[object] = [object_id, type, size]
    end

    def request_info(object)
      write_command("info #{object}\n")
      line = read_line
      return if line == "#{object} missing\n"

      parse_header(line)
    end

    def parse_header(line)
      match = /\A([0-9a-f]{40,64}) ([a-z]+) ([0-9]+)\n\z/.match(line)
      raise Error, "Git returned invalid cat-file metadata" unless match

      size = Integer(match[3], 10)
      [match[1], match[2], size]
    rescue ArgumentError
      raise Error, "Git returned an invalid object size"
    end

    def write_command(command)
      offset = 0
      while offset < command.bytesize
        @budget.check!
        readers = @stderr.closed? ? [] : [@stderr]
        ready = IO.select(readers, [@stdin], nil, [@budget.remaining_seconds, BoundedGitCommand::WATCH_INTERVAL_SECONDS].min)
        unless ready
          @budget.check!
          next
        end
        drain_stderr if ready.first.include?(@stderr)
        next unless ready[1].include?(@stdin)

        written = @stdin.write_nonblock(command.byteslice(offset..), exception: false)
        next if written == :wait_writable

        offset += written
      end
      @stdin.flush
    rescue Errno::EPIPE, IOError => error
      raise Error, "git cat-file closed its input: #{error.message}"
    end

    def read_line
      loop do
        if (newline = @buffer.index("\n"))
          raise Error, "Git cat-file metadata exceeds #{HEADER_LIMIT} bytes" if newline + 1 > HEADER_LIMIT

          return @buffer.slice!(0, newline + 1)
        end
        raise Error, "Git cat-file metadata exceeds #{HEADER_LIMIT} bytes" if @buffer.bytesize >= HEADER_LIMIT

        read_more
      end
    end

    def read_exact(length)
      output = +"".b
      while output.bytesize < length
        if @buffer.empty?
          read_more([16 * 1024, length - output.bytesize].min)
        end
        take = [length - output.bytesize, @buffer.bytesize].min
        output << @buffer.slice!(0, take)
      end
      output
    end

    def read_more(max_length = 16 * 1024)
      loop do
        @budget.check!
        readers = [@stdout]
        readers << @stderr unless @stderr.closed?
        ready = IO.select(readers, nil, nil, [@budget.remaining_seconds, BoundedGitCommand::WATCH_INTERVAL_SECONDS].min)
        unless ready
          @budget.check!
          next
        end

        drain_stderr if ready.first.include?(@stderr)
        next unless ready.first.include?(@stdout)

        chunk = @stdout.read_nonblock(max_length, exception: false)
        raise Error, "git cat-file ended unexpectedly: #{stderr_detail}" if chunk.nil?
        next if chunk == :wait_readable

        @budget.consume(:git_output_bytes, chunk.bytesize)
        @buffer << chunk
        return
      end
    end

    def stderr_detail
      drain_stderr unless @stderr.closed?
      return "no diagnostic" if @stderr_buffer.empty?

      @stderr_buffer.lines.first.to_s.strip
    rescue IOError
      "no diagnostic"
    end

    def wait_for_exit
      return unless @pid
      if @budget.failed?
        BoundedGitCommand.terminate_process_group(@pid)
        @pid = nil
        return
      end

      loop do
        result, = Process.wait2(@pid, Process::WNOHANG)
        if result
          @pid = nil
          return
        end
        drain_stderr unless @stderr.closed?
        @budget.check!
        IO.select(nil, nil, nil, [@budget.remaining_seconds, BoundedGitCommand::WATCH_INTERVAL_SECONDS].min)
      end
    rescue WorkflowResourceBudget::Exceeded
      BoundedGitCommand.terminate_process_group(@pid) if @pid
      @pid = nil
      raise
    end

    def drain_stderr
      loop do
        chunk = @stderr.read_nonblock(16 * 1024, exception: false)
        if chunk.nil?
          @stderr.close
          return
        end
        return if chunk == :wait_readable

        @budget.consume(:git_output_bytes, chunk.bytesize)
        @stderr_buffer << chunk
      end
    end
  end

  CommittedYamlFile = Struct.new(:path, :label, :object, :workflow, :size, :budgeted, keyword_init: true)
  CommittedNodeExecutable = Struct.new(:path, :object, :size, :mode, :field, :label, :line, keyword_init: true)

  attr_reader :errors, :budget

  def initialize(
    root,
    local_action_policies: WorkflowSecurityChecker::APPROVED_LOCAL_ACTIONS,
    budget: WorkflowResourceBudget.new
  )
    @root = Pathname(root).expand_path
    @budget = budget
    @local_action_policies = local_action_policies
    @errors = []
    @committed_node_executables = []
  end

  def check
    pin_repository_root
    return errors unless prepare_repository

    sources = committed_yaml_sources
    validate_committed_rust_toolchain
    local_actions = []
    if sources
      committed_checker = WorkflowSecurityChecker.new(
        @root,
        repository_directory: method(:committed_directory?),
        local_action_policies: @local_action_policies,
        budget: @budget
      )
      sources.each do |entry|
        source, size = read_blob(entry.object, entry.label)
        next unless source

        committed_checker.check_sources(
          [WorkflowSecurityChecker::SourceFile.new(
            path: entry.path,
            label: entry.label,
            source: source,
            workflow: entry.workflow,
            candidate_size: size,
            budgeted: entry.budgeted
          )],
          require_workflow: false
        )
        source = nil
      end
      committed_checker.check_sources([], require_workflow: true) if sources.none?(&:workflow)
      committed_sources = committed_checker.scanned_sources.dup
      validate_committed_local_actions(committed_checker)
      errors.concat(committed_checker.errors)
      local_actions = committed_checker.local_action_references
    end

    check_index_agreement(local_actions)
    validate_worktree_node_executables
    worktree_checker = WorkflowSecurityChecker.new(
      @root,
      repository_directory: method(:committed_directory?),
      local_action_policies: @local_action_policies,
      budget: @budget
    )
    errors.concat(worktree_checker.check)
    if @budget.failed?
      @budget.fail_closed(errors)
      return errors
    end
    compare_worktree_sources(committed_sources, worktree_checker.scanned_sources) if sources
    validate_repository_root
    errors.uniq!
    errors
  rescue WorkflowResourceBudget::Exceeded
    @budget.fail_closed(errors)
    errors
  rescue SystemCallError => error
    add_error("repository could not be inspected safely: #{error.message}")
    errors
  ensure
    begin
      @object_reader&.close
    rescue WorkflowResourceBudget::Exceeded
      @budget.fail_closed(errors)
    end
    @root_directory&.close
  end

  private

  def pin_repository_root
    root_lstat = @root.lstat
    if root_lstat.symlink?
      add_error("repository root is a symlink")
      return
    end
    unless root_lstat.directory?
      add_error("repository root is not a directory")
      return
    end

    @root_directory = Dir.open(@root.to_s)
    @root_fingerprint = fingerprint(directory_stat(@root_directory))
    add_error("repository root changed while it was opened") unless fingerprint(root_lstat) == @root_fingerprint
  end

  def prepare_repository
    return false unless @root_directory && errors.empty?
    unless File.executable?(GIT)
      add_error("trusted Git executable is unavailable at #{GIT}")
      return false
    end

    git_dir_output, status = initial_git("rev-parse", "--absolute-git-dir")
    return git_failure("locate Git directory", git_dir_output, status) unless status.success?

    @git_dir = Pathname(git_dir_output.chomp).expand_path
    head_output, status = git("rev-parse", "--verify", "HEAD^{commit}")
    return git_failure("resolve HEAD commit", head_output, status) unless status.success?

    @head = head_output.chomp
    unless /\A[0-9a-f]{40,64}\z/.match?(@head)
      add_error("Git returned an invalid HEAD object name")
      return false
    end
    true
  end

  def head_tree_object
    return @head_tree if @head_tree

    tree_output, status = git("rev-parse", "--verify", "#{@head}^{tree}")
    return git_failure("resolve HEAD tree", tree_output, status) unless status.success?

    @head_tree = tree_output.chomp
    unless /\A[0-9a-f]{40,64}\z/.match?(@head_tree) && @head_tree.length == @head.length
      add_error("Git returned an invalid HEAD tree object name")
      return
    end
    @head_tree
  end

  def validate_committed_rust_toolchain
    tree = head_tree_object
    return unless tree

    overrides = raw_tree_entries(tree).select do |_mode, name, _object|
      WorkflowSecurityChecker.rustup_toolchain_override_name(name)
    end
    overrides.each do |_mode, name, _object|
      canonical = WorkflowSecurityChecker.rustup_toolchain_override_name(name)
      next if name == "rust-toolchain.toml"

      add_error(
        "HEAD contains untrusted rustup toolchain override #{name.dump} " \
        "(portable identity #{canonical.inspect})"
      )
    end

    trusted = overrides.find { |_mode, name, _object| name == "rust-toolchain.toml" }
    unless trusted
      add_error("HEAD is missing the trusted rust-toolchain.toml override")
      return
    end

    mode, _name, object = trusted
    unless mode == "100644"
      add_error("HEAD rust-toolchain.toml must be a non-executable regular file")
      return
    end

    source, = read_blob(object, "rust-toolchain.toml")
    return unless source
    return if source == WorkflowSecurityChecker::TRUSTED_RUST_TOOLCHAIN_TOML

    add_error(
      "HEAD rust-toolchain.toml must pin Rust #{WorkflowSecurityChecker::RUST_TOOLCHAIN_VERSION} " \
      "with the reviewed components and targets"
    )
  end

  def committed_yaml_sources
    output, status = git("ls-tree", "-r", "-z", "--full-tree", @head, "--", GIT_PATHSPEC)
    return git_failure("read the HEAD .github tree", output, status) unless status.success?

    sources = []
    output.split("\0", -1).each do |record|
      next if record.empty?

      match = /\A([0-7]{6}) ([a-z]+) ([0-9a-f]{40,64})\t(.*)\z/m.match(record)
      unless match
        add_error("HEAD contains an unparseable .github tree entry")
        next
      end

      mode, type, object, path = match.captures
      consume_tree_path(path)
      unless path == ".github" || path.start_with?(".github/")
        add_error("HEAD returned an entry outside .github: #{path.dump}")
        next
      end
      unless type == "blob" && %w[100644 100755].include?(mode)
        add_error("#{path.dump} has unsupported Git mode #{mode} and type #{type}")
        next
      end
      next unless path.end_with?(".yaml", ".yml")

      components = path.split("/", -1)
      sources << CommittedYamlFile.new(
        path: @root.join(path),
        label: path,
        object: object,
        workflow: components.length == 3 && components[0] == ".github" && components[1] == "workflows"
      )
    end
    sources.sort_by! { |source| source.label.b }
    sources.each do |source|
      source.size = object_reader.blob_size(source.object)
      @budget.consume(:yaml_files)
      @budget.consume(:candidate_bytes, source.size)
      source.budgeted = true
    end
    sources
  rescue BatchGitObjectReader::Error => error
    add_error("could not preflight HEAD YAML blobs: #{error.message}")
    nil
  end

  def read_blob(object, path)
    size, output = object_reader.read_blob(object)
    if size > WorkflowSecurityChecker::MAX_SOURCE_BYTES
      return ["x" * (WorkflowSecurityChecker::MAX_SOURCE_BYTES + 1), size]
    end

    unless output.bytesize == size
      add_error("#{path.dump} changed while its HEAD blob was read")
      return
    end
    [output, size]
  rescue BatchGitObjectReader::Error => error
    add_error("could not read #{path.dump} from HEAD: #{error.message}")
    nil
  end

  def committed_directory?(path)
    return true if path == "."

    object_reader.object_type("#{@head}:#{path}") == "tree"
  rescue BatchGitObjectReader::Error => error
    add_error("could not inspect committed directory #{path.dump}: #{error.message}")
    false
  end

  def object_reader
    @object_reader ||= BatchGitObjectReader.new(
      [
        GIT,
        "--no-pager",
        *GIT_CONFIG,
        "--git-dir=#{@git_dir}",
        "--work-tree=#{@root}",
        "cat-file",
        "--batch-command"
      ],
      @budget
    )
  end

  def validate_committed_local_actions(checker)
    checked_paths = {}
    action_edges = Hash.new { |edges, path| edges[path] = [] }
    reference_index = 0
    depth = 0

    while reference_index < checker.local_action_references.length
      references = checker.local_action_references[reference_index..]
      reference_index = checker.local_action_references.length
      pending = references.reject { |action| checked_paths.key?(action.path) }
      pending.each { |action| checked_paths[action.path] = true }
      next if pending.empty?

      depth += 1
      @budget.observe(:recursive_depth, depth)
      pending.each { @budget.consume(:recursive_manifests) }
      entries = head_tree_entries_for(pending.map(&:path))
      next unless entries

      pending.each do |action|
        label = action.path.empty? ? "$/" : "$/#{action.path}"
        unless action.path.empty?
          type = object_reader.object_type("#{@head}:#{action.path}")
          if type.nil?
            add_error("#{action.label}:#{action.line} local action #{label} does not exist in the workflow commit")
            next
          end
          unless type == "tree"
            add_error("#{action.label}:#{action.line} local action #{label} is not a directory in the workflow commit")
            next
          end
        end

        prefix = action.path.empty? ? "" : "#{action.path}/"
        action_entries = entries.select { |_mode, _type, _object, path| path.start_with?(prefix) }
        action_entries.each do |mode, type, _object, path|
          if mode == "120000"
            add_error("#{action.label}:#{action.line} local action #{label} contains symlink #{path.dump}")
          elsif mode == "160000" || type == "commit"
            add_error("#{action.label}:#{action.line} local action #{label} contains nested repository #{path.dump}")
          end
        end

        manifests = %w[action.yml action.yaml].each_with_object([]) do |name, found|
          path = "#{prefix}#{name}"
          entry = action_entries.find { |_mode, _type, _object, candidate| candidate == path }
          found << [path, entry] if entry
        end
        if manifests.empty?
          add_error("#{action.label}:#{action.line} local action #{label} has no action.yml or action.yaml in the workflow commit")
        elsif manifests.length > 1
          add_error("#{action.label}:#{action.line} local action #{label} has both action.yml and action.yaml")
        elsif !%w[100644 100755].include?(manifests.first[1][0]) || manifests.first[1][1] != "blob"
          add_error("#{action.label}:#{action.line} local action manifest #{manifests.first[0].dump} is not a regular file")
        else
          manifest_path, manifest_entry = manifests.first
          manifest_size = object_reader.blob_size(manifest_entry[2])
          @budget.consume(:yaml_files)
          @budget.consume(:candidate_bytes, manifest_size)
          source, size = read_blob(manifest_entry[2], manifest_path)
          next unless source

          dependency_start = checker.local_action_dependencies.length
          checker.check_sources(
            [WorkflowSecurityChecker::SourceFile.new(
              path: @root.join(manifest_path),
              label: manifest_path,
              source: source,
              workflow: false,
              candidate_size: size,
              budgeted: true,
              local_action_path: action.path
            )],
            require_workflow: false
          )
          action_edges[action.path].concat(
            checker.local_action_dependencies[dependency_start..].to_a.map(&:path)
          )
          source = nil
          validate_committed_node_executables(
            checker.local_node_executables.select { |executable| executable.action_path == action.path },
            action_entries,
            prefix,
            label
          )
        end
      end
    end
    reject_local_action_cycles(action_edges)
  rescue BatchGitObjectReader::Error => error
    add_error("could not inspect local actions in the workflow commit: #{error.message}")
  end

  def reject_local_action_cycles(edges)
    state = {}
    stack = []
    visit = lambda do |path|
      @budget.check!
      state[path] = :active
      stack << path
      edges.fetch(path, []).uniq.sort_by(&:b).each do |dependency|
        @budget.check!
        if state[dependency] == :active
          cycle_start = stack.index(dependency)
          return stack[cycle_start..] + [dependency]
        end
        next if state[dependency] == :complete

        cycle = visit.call(dependency)
        return cycle if cycle
      end
      stack.pop
      state[path] = :complete
      nil
    end

    cycle = nil
    edges.keys.sort_by(&:b).each do |path|
      next if state[path]

      cycle = visit.call(path)
      break if cycle
    end
    return unless cycle

    members = cycle[0...-1]
    canonical = members.each_index.map { |index| members.rotate(index) }.min_by do |rotation|
      rotation.join("\0").b
    end
    canonical << canonical.first
    labels = canonical.map { |path| path.empty? ? "$/" : "$/#{path}" }
    add_error("local composite action dependency cycle detected: #{labels.join(' -> ')}")
  end

  def validate_committed_node_executables(executables, action_entries, prefix, action_label)
    executables.each do |executable|
      target = "#{prefix}#{executable.relative_path}"
      case_matches = action_entries.select do |_mode, _type, _object, path|
        path.downcase == target.downcase
      end
      if case_matches.any? { |_mode, _type, _object, path| path != target }
        add_error(
          "#{executable.label}:#{executable.line} local Node action #{action_label} #{executable.field} " \
          "path #{executable.relative_path.inspect} is case-ambiguous in the workflow commit"
        )
        next
      end

      entry = case_matches.find { |_mode, _type, _object, path| path == target }
      unless entry
        add_error(
          "#{executable.label}:#{executable.line} local Node action #{action_label} #{executable.field} " \
          "target #{target.inspect} is absent from the validated action tree"
        )
        next
      end

      mode, type, object, = entry
      raw_mode, raw_object = committed_tree_entry(target)
      unless %w[100644 100755].include?(mode) && type == "blob" &&
             %w[100644 100755].include?(raw_mode) && raw_object == object
        add_error(
          "#{executable.label}:#{executable.line} local Node action #{action_label} #{executable.field} " \
          "target #{target.inspect} is not a regular blob in the workflow commit"
        )
        next
      end

      size = object_reader.blob_size(object)
      @committed_node_executables << CommittedNodeExecutable.new(
        path: target,
        object: object,
        size: size,
        mode: mode,
        field: executable.field,
        label: executable.label,
        line: executable.line
      )
    end
  end

  def committed_tree_entry(path)
    tree = head_tree_object
    return unless tree

    components = path.split("/", -1)
    components.each_with_index do |component, index|
      entry = raw_tree_entries(tree).find { |_mode, name, _object| name == component }
      return unless entry

      mode, _name, object = entry
      return [mode, object] if index == components.length - 1
      return unless mode == "40000"

      tree = object
    end
    nil
  end

  def raw_tree_entries(object)
    @raw_tree_entries ||= {}
    return @raw_tree_entries.fetch(object) if @raw_tree_entries.key?(object)

    contents = object_reader.read_tree(object)
    object_bytes = @head.length / 2
    offset = 0
    entries = []
    while offset < contents.bytesize
      space = contents.index(" ", offset)
      nul = space && contents.index("\0", space + 1)
      object_end = nul && nul + 1 + object_bytes
      unless space && nul && object_end <= contents.bytesize
        raise BatchGitObjectReader::Error, "Git returned a malformed raw tree object"
      end

      mode = contents.byteslice(offset, space - offset)
      name = contents.byteslice(space + 1, nul - space - 1)
      object_name = contents.byteslice(nul + 1, object_bytes).unpack1("H*")
      unless /\A[0-7]+\z/.match?(mode) && !name.empty? && !name.include?("/")
        raise BatchGitObjectReader::Error, "Git returned an invalid raw tree entry"
      end
      entries << [mode, name, object_name]
      offset = object_end
    end
    @raw_tree_entries[object] = entries
  end

  def validate_worktree_node_executables
    @committed_node_executables.each do |executable|
      validate_worktree_node_executable(executable)
    end
  end

  def validate_worktree_node_executable(executable)
    components = executable.path.split("/", -1)
    handles = []
    parent_fd = @root_directory.fileno

    components.each_with_index do |component, index|
      io = PosixOpenAt.open(parent_fd, component)
      stat = io.stat
      final = index == components.length - 1
      expected_type = final ? :file? : :directory?
      unless stat.public_send(expected_type)
        add_error("local Node executable #{executable.path.inspect} is not a regular worktree file")
        return
      end
      handles << [parent_fd, component, io, fingerprint(stat)]
      parent_fd = io.fileno
    end

    file = handles.last.fetch(2)
    opened = file.stat
    contents = file.read(executable.size + 1)
    after_read = file.stat
    object = git_blob_object_id(contents, executable.object.length)
    unless contents.bytesize == executable.size && fingerprint(opened) == fingerprint(after_read) && object == executable.object
      add_error(
        "#{executable.label}:#{executable.line} worktree local Node executable #{executable.path.inspect} " \
        "does not match committed blob #{executable.object}"
      )
    end

    handles.each do |directory_fd, component, original, expected_fingerprint|
      current = PosixOpenAt.open(directory_fd, component)
      unless fingerprint(current.stat) == expected_fingerprint && fingerprint(original.stat) == expected_fingerprint
        add_error("worktree local Node executable #{executable.path.inspect} changed or was replaced during validation")
        break
      end
    ensure
      current&.close unless current&.closed?
    end
  rescue Errno::ELOOP
    add_error("worktree local Node executable #{executable.path.inspect} is a symlink")
  rescue Errno::ENOENT
    add_error("worktree local Node executable #{executable.path.inspect} is missing")
  rescue SystemCallError => error
    add_error("worktree local Node executable #{executable.path.inspect} could not be inspected safely: #{error.message}")
  ensure
    handles&.reverse_each do |_directory_fd, _component, io, _fingerprint|
      io.close unless io.closed?
    end
  end

  def git_blob_object_id(contents, object_length)
    digest = case object_length
             when 40 then Digest::SHA1.new
             when 64 then Digest::SHA256.new
             else
               raise ArgumentError, "unsupported Git object name length #{object_length}"
             end
    digest << "blob #{contents.bytesize}\0"
    digest << contents
    digest.hexdigest
  end

  def head_tree_entries_for(paths)
    arguments = ["ls-tree", "-r", "-z", "--full-tree", @head]
    arguments.concat(["--", *paths.map { |path| literal_pathspec(path) }]) unless paths.include?("")
    output, status = git(*arguments)
    return git_failure("inspect local action tree", output, status) unless status.success?

    output.split("\0", -1).reject(&:empty?).each_with_object([]) do |record, parsed|
      entry = parse_tree_entry(record)
      parsed << entry if entry
    end
  end

  def parse_tree_entry(record)
    match = /\A([0-7]{6}) ([a-z]+) ([0-9a-f]{40,64})\t(.*)\z/m.match(record)
    unless match
      add_error("workflow commit contains an unparseable local action tree entry")
      return
    end
    entry = match.captures
    consume_tree_path(entry.last)
    entry
  end

  def consume_tree_path(path)
    @budget.consume(:git_tree_entries)
    @budget.observe(:git_tree_depth, path.split("/", -1).length)
  end

  def literal_pathspec(path)
    ":(literal)#{path}"
  end

  def check_index_agreement(local_actions)
    check_clean_command(
      "Git index differs from HEAD under .github",
      "diff-index", "--cached", "--quiet", "--no-ext-diff", "--no-textconv",
      "--ignore-submodules=none", @head, "--", GIT_PATHSPEC
    )
    check_clean_command(
      "worktree differs from the Git index under .github",
      "diff-files", "--quiet", "--no-ext-diff", "--no-textconv",
      "--ignore-submodules=none", "--", GIT_PATHSPEC
    )

    output, status = git("ls-files", "--others", "-z", "--", GIT_PATHSPEC)
    if !status.success?
      git_failure("find untracked .github files", output, status)
    elsif !output.empty?
      add_error("worktree contains untracked files under .github")
    end

    output, status = git("ls-files", "--unmerged", "-z", "--", GIT_PATHSPEC)
    if !status.success?
      git_failure("find unmerged .github entries", output, status)
    elsif !output.empty?
      add_error("Git index contains unmerged entries under .github")
    end

    sparse_output, sparse_status = git("config", "--bool", "--get", "core.sparseCheckout")
    if sparse_status.success? && sparse_output.chomp == "true"
      add_error("sparse checkout is not supported by the workflow security check")
    elsif !sparse_status.success? && sparse_status.exitstatus != 1
      git_failure("read sparse-checkout configuration", sparse_output, sparse_status)
    end

    check_index_flags("-v", "assume-unchanged")
    check_index_flags("-f", "fsmonitor-valid")

    local_actions.map(&:path).uniq.each do |path|
      label = path.empty? ? "$/" : "$/#{path}"
      pathspec = path.empty? ? ":(top)" : literal_pathspec(path)
      check_clean_command(
        "Git index differs from HEAD under local action #{label}",
        "diff-index", "--cached", "--quiet", "--no-ext-diff", "--no-textconv",
        "--ignore-submodules=none", @head, "--", pathspec
      )
      check_clean_command(
        "worktree differs from the Git index under local action #{label}",
        "diff-files", "--quiet", "--no-ext-diff", "--no-textconv",
        "--ignore-submodules=none", "--", pathspec
      )

      output, status = git("ls-files", "--others", "-z", "--", pathspec)
      if !status.success?
        git_failure("find untracked files under local action #{label}", output, status)
      elsif !output.empty?
        add_error("worktree contains untracked files under local action #{label}")
      end
    end
  end

  def compare_worktree_sources(committed, worktree)
    committed_manifest = committed.to_h { |source| [source.label.b, source.digest] }
    worktree_manifest = worktree.to_h { |source| [source.label.b, source.digest] }
    return if committed_manifest == worktree_manifest

    add_error("descriptor-pinned worktree YAML under .github does not match HEAD")
  end

  def check_index_flags(flag, label)
    output, status = git("ls-files", flag, "-z")
    return git_failure("inspect Git index flags", output, status) unless status.success?

    entries = output.split("\0", -1)
    if entries.any? { |entry| !entry.empty? && entry.getbyte(0).between?(97, 122) }
      add_error("Git index uses #{label} entries; a full checkout is required")
    end
    if entries.any? { |entry| entry.start_with?("S ", "s ") }
      add_error("Git index contains skip-worktree entries; sparse checkout is not supported")
    end
  end

  def check_clean_command(message, *arguments)
    output, status = git(*arguments)
    if status.exitstatus == 1
      add_error(message)
    elsif !status.success?
      git_failure(message, output, status)
    end
  end

  def validate_repository_root
    current = @root.lstat
    opened = directory_stat(@root_directory)
    unless fingerprint(current) == @root_fingerprint && fingerprint(opened) == @root_fingerprint
      add_error("repository root changed or was replaced during workflow security check")
    end
  rescue Errno::ENOENT
    add_error("repository root disappeared during workflow security check")
  end

  def initial_git(*arguments)
    run_git("-C", @root.to_s, *arguments)
  end

  def git(*arguments)
    run_git("--git-dir=#{@git_dir}", "--work-tree=#{@root}", *arguments)
  end

  def run_git(*arguments)
    stdout, stderr, status = BoundedGitCommand.run(
      SAFE_ENV,
      [GIT, "--no-pager", *GIT_CONFIG, *arguments],
      @budget
    )
    [stdout, status.success? ? status : CommandStatus.new(status, stderr)]
  end

  CommandStatus = Struct.new(:status, :stderr) do
    def success?
      status.success?
    end

    def exitstatus
      status.exitstatus
    end
  end

  def git_failure(action, output, status)
    detail = status.respond_to?(:stderr) ? status.stderr : output
    detail = detail.to_s.lines.first.to_s.strip
    add_error("could not #{action}: Git exited #{status.exitstatus}#{detail.empty? ? "" : ": #{detail}"}")
    nil
  end

  def add_error(message)
    @budget.consume(:errors)
    @errors << message
  end

  def directory_stat(directory)
    IO.new(directory.fileno, autoclose: false).stat
  end

  def fingerprint(stat)
    [stat.dev, stat.ino, stat.ftype, stat.mode, stat.size, stat.mtime.to_i, stat.mtime.nsec, stat.ctime.to_i, stat.ctime.nsec]
  end
end

if $PROGRAM_NAME == __FILE__
  root = ARGV.empty? ? Pathname(__dir__).parent : Pathname(ARGV.fetch(0))
  checker = RepositoryWorkflowSecurityChecker.new(root)
  errors = checker.check

  if errors.empty?
    puts "workflow security: all checks passed"
  else
    errors.each { |error| warn "workflow security: #{error}" }
    warn "workflow security: #{errors.length} error(s) found"
    exit 1
  end
end
