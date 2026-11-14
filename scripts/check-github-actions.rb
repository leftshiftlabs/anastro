#!/usr/bin/env ruby
# frozen_string_literal: true

# Psych is Ruby's standard YAML parser and is backed by libyaml. GitHub's
# Ubuntu runner image includes Ruby, so this checker does not install or fetch
# executable code. Parser documentation: https://ruby-doc.org/stdlib/libdoc/psych/rdoc/Psych.html

require "fiddle"
require "open3"
require "pathname"
require "psych"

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
  CONTROL_PREFIXES = %w[! do elif else if then until while { }].freeze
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
    %w[ruby scripts/test-check-github-actions.rb],
    %w[cargo fmt --all --check],
    %w[cargo clippy --workspace --all-targets -- -D warnings],
    %w[cargo xtask codegen --check],
    %w[cargo test --workspace],
    %w[pnpm install --frozen-lockfile --filter @anastro/web],
    %w[pnpm install --frozen-lockfile --filter @anastro/agents],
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

  def initialize(digest_pattern)
    @digest_pattern = digest_pattern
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
        tokens << Token.new(kind: :operator, value: ";")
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

  def analyze_command(tokens, variables, findings)
    analyze_redirections(tokens, findings)
    words = command_words(tokens)
    return if words.empty?

    values = words.map { |word| word.resolve(variables) }
    index = 0
    index += 1 while CONTROL_PREFIXES.include?(values[index])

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
      unless direct && APPROVED_WORKFLOW_COMMANDS.include?(command)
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
      return if !images.empty? && !invalid_offset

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
    return if image && @digest_pattern.match?(image)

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
  YAML_EXTENSIONS = %w[.yaml .yml].freeze
  MAX_SOURCE_BYTES = 1024 * 1024
  MAX_AST_NODES = 10_000
  MAX_SCALAR_BYTES = 128 * 1024
  MAX_NESTING = 100
  SHA_40 = /\A[0-9a-fA-F]{40}\z/
  SHA_256_IMAGE = /@sha256:[0-9a-fA-F]{64}\z/
  EXACT_VERSION = /\A[0-9]+\.[0-9]+\.[0-9]+\z/
  # The comment names the upstream ref represented by the pinned SHA. Accept
  # exact SemVer-style tags and conventional default branches, not prose.
  ACTION_VERSION_ANNOTATION = /\A(?:v?[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?|main|master)\z/
  BLOCK_SCALAR_STYLES = [Psych::Nodes::Scalar::LITERAL, Psych::Nodes::Scalar::FOLDED].freeze
  GITHUB_OWNER = /\A[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?\z/
  GITHUB_REPOSITORY = /\A[A-Za-z0-9_.-]+\z/
  REMOTE_ACTION = /\A([^\/@\s]+)\/([^\/@\s]+)((?:\/[^\/@\s]+)*)@([^@\s]+)\z/
  ACTION_PATH_SEGMENT = /\A[A-Za-z0-9_.-]+\z/
  WINDOWS_RESERVED_PATH_SEGMENT = /\A(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|\z)/i
  RUNTIME_VERSION_RULES = {
    "actions/setup-node" => ["node-version", "setup-node runtime"],
    "dtolnay/rust-toolchain" => ["toolchain", "Rust toolchain"]
  }.freeze
  APPROVED_RUNNER_OS = {
    "ubuntu-latest" => "linux",
    "macos-latest" => "macos",
    "windows-latest" => "windows"
  }.freeze
  # A run step inherits workflow, job, and step env entries. None of the
  # repository's commands needs a caller-supplied variable, so keep this empty
  # until a concrete name and exact value have been reviewed together.
  APPROVED_RUN_ENVIRONMENT = {}.freeze
  # These are repository directories used by the live workflows. Each entry is
  # also required to be a directory in the pinned commit, so a symlink cannot
  # redirect a run step outside GITHUB_WORKSPACE.
  APPROVED_WORKING_DIRECTORIES = %w[. agents web].freeze
  ENVIRONMENT_NAME = /\A[A-Za-z_][A-Za-z0-9_]*\z/
  TOP_LEVEL_PERMISSIONS = { "contents" => "read" }.freeze
  PERMISSION_LEVELS = { "none" => 0, "read" => 1, "write" => 2 }.freeze
  EXECUTABLE_REDIRECTING_ENVIRONMENT = %w[
    BASH_ENV BASHOPTS ENV HOME PATH PATHEXT SHELLOPTS
    XDG_CONFIG_DIRS XDG_CONFIG_HOME XDG_DATA_DIRS XDG_DATA_HOME XDG_RUNTIME_DIR
  ].freeze
  CONTAINER_ENVIRONMENT_PREFIXES = %w[DOCKER_ CONTAINER_ CONTAINERS_ PODMAN_].freeze

  attr_reader :errors, :local_action_references, :scanned_sources

  SourceFile = Struct.new(:path, :label, :source, :workflow, keyword_init: true)

  def initialize(root, repository_directory: nil)
    @root = Pathname(root).expand_path
    @repository_directory = repository_directory
    @errors = []
    @local_action_references = []
  end

  def check
    files = discover_yaml_sources(@root.join(".github"))
    @scanned_sources = files
    check_sources(files)
    validate_pinned_tree(files)

    errors
  ensure
    @directories&.reverse_each { |directory| close_directory(directory.stream) }
    close_directory(@root_directory) if @root_directory
  end

  def check_sources(files, require_workflow: true)
    workflows = files.select(&:workflow)

    add_error(".github/workflows contains no workflow files") if require_workflow && workflows.empty?

    files.each do |file|
      parsed = parse(file.path, file.source)
      next unless parsed

      check_common(parsed)
      if file.workflow
        check_workflow(parsed)
      else
        check_action_metadata(parsed)
      end
    end

    errors
  end

  private

  ParsedYaml = Struct.new(:path, :label, :source, :lines, :root, keyword_init: true)
  LocalActionReference = Struct.new(:path, :label, :line, keyword_init: true)
  Directory = Struct.new(:path, :label, :components, :stream, :parent, :name, :fingerprint, keyword_init: true)
  YamlFile = Struct.new(:path, :label, :components, :parent, :name, :fingerprint, :source, :workflow, keyword_init: true)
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
    handle.stream.each_child.to_a.sort_by(&:b).each do |name|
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
    source = read_yaml_file(path, io, opened)
    return unless source

    YamlFile.new(
      path: path,
      label: label,
      components: components,
      parent: parent,
      name: name,
      fingerprint: fingerprint(opened),
      source: source,
      workflow: components.length == 2 && components.first == "workflows"
    )
  rescue SystemCallError => error
    report_filesystem_error(label, error)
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
    def initialize
      super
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
      count_node
      super
    end

    def scalar(value, anchor, tag, plain, quoted, style)
      if value.bytesize > MAX_SCALAR_BYTES
        limit!("scalar exceeds #{MAX_SCALAR_BYTES} bytes")
      end
      count_node
      super
    end

    def alias(anchor)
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

    builder = ResourceLimitedTreeBuilder.new
    Psych::Parser.new(builder).parse(source, label)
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

  def check_common(parsed)
    each_mapping(parsed.root) do |mapping|
      mapping_pairs(mapping).each do |key, value|
        next unless key.is_a?(Psych::Nodes::Scalar)

        case key.value
        when "uses"
          check_uses(parsed, key, value)
        when "image"
          check_container_image(parsed, value)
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
      check_checkout_inputs(parsed, mapping)
    end
  end

  def check_workflow(parsed)
    root = parsed.root
    triggers = workflow_triggers(root)
    risky = triggers & %w[pull_request_target workflow_run]
    unless risky.empty?
      add_error("#{parsed.label} uses #{risky.join(' or ')}; add a narrowly scoped policy before enabling this trigger")
    end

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

    mapping_pairs(jobs).each do |job_key, job|
      next unless job_key.is_a?(Psych::Nodes::Scalar) && job.is_a?(Psych::Nodes::Mapping)

      job_permissions = mapping_value(job, "permissions")
      if job_permissions
        check_job_permissions(parsed, job_permissions, "job #{job_key.value.inspect}")
      end

      check_job_run_steps(parsed, job_key, job, workflow_environment, workflow_defaults)
    end
  end

  def check_job_run_steps(parsed, job_key, job, workflow_environment, workflow_defaults)
    location = "job #{job_key.value.inspect}"
    job_environment = read_environment(parsed, mapping_value(job, "env"), location)
    job_defaults = read_run_defaults(parsed, mapping_value(job, "defaults"), location)
    steps = mapping_value(job, "steps")
    return unless steps.is_a?(Psych::Nodes::Sequence)

    run_steps = steps.children.select do |step|
      step.is_a?(Psych::Nodes::Mapping) && mapping_value(step, "run")
    end
    runner_os = runner_os(parsed, mapping_value(job, "runs-on"), location) unless run_steps.empty?
    container = mapping_value(job, "container")
    effective_defaults = workflow_defaults.merge(job_defaults)

    steps.children.each_with_index do |step, index|
      next unless step.is_a?(Psych::Nodes::Mapping)

      step_location = "#{location} step #{index + 1}"
      step_environment = read_environment(parsed, mapping_value(step, "env"), step_location)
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

  def read_environment(parsed, environment, location)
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

      if value.value.include?("${{")
        add_node_error(parsed, value, "#{location} environment variable #{name.value.inspect} must not use expressions")
      end

      approved = APPROVED_RUN_ENVIRONMENT[name.value]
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

  def runner_os(parsed, runs_on, location)
    unless runs_on.is_a?(Psych::Nodes::Scalar) && !runs_on.value.include?("${{")
      add_node_error(parsed, runs_on || parsed.root, "#{location} runner OS cannot be determined from runs-on")
      return
    end

    os = APPROVED_RUNNER_OS[runs_on.value]
    return os if os

    add_node_error(parsed, runs_on, "#{location} runner OS cannot be determined from runs-on #{runs_on.value.inspect}")
    nil
  end

  def check_declared_shell(parsed, shell, location)
    unless shell.is_a?(Psych::Nodes::Scalar) && shell.value == "bash"
      value = shell.is_a?(Psych::Nodes::Scalar) ? shell.value.inspect : shell.class.name
      add_node_error(parsed, shell, "#{location} uses unapproved shell #{value}; only the built-in bash shell is allowed")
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

  def check_action_metadata(parsed)
    runs = mapping_value(parsed.root, "runs")
    return unless runs.is_a?(Psych::Nodes::Mapping)

    using = mapping_value(runs, "using")
    return unless using.is_a?(Psych::Nodes::Scalar) && using.value == "composite"

    steps = mapping_value(runs, "steps")
    return unless steps.is_a?(Psych::Nodes::Sequence)

    steps.children.each_with_index do |step, index|
      next unless step.is_a?(Psych::Nodes::Mapping)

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

  def workflow_triggers(root)
    value = mapping_value(root, "on")
    case value
    when Psych::Nodes::Mapping
      mapping_pairs(value).each_with_object([]) do |(key, _), names|
        names << key.value if key.is_a?(Psych::Nodes::Scalar)
      end
    when Psych::Nodes::Sequence
      value.children.each_with_object([]) do |item, names|
        names << item.value.strip if item.is_a?(Psych::Nodes::Scalar)
      end
    when Psych::Nodes::Scalar
      [value.value.strip]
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

    return if version_annotation?(parsed, key, value)

    add_node_error(parsed, value, "pinned action needs an adjacent version comment")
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

  def check_checkout_inputs(parsed, mapping)
    uses = mapping_value(mapping, "uses")
    return unless uses.is_a?(Psych::Nodes::Scalar)

    action = remote_action_reference(uses.value)
    return unless action&.canonical_identity == "actions/checkout"

    mapping_pairs(mapping).each do |key, _value|
      next unless key.is_a?(Psych::Nodes::Scalar)
      next if %w[uses with].include?(key.value)

      add_node_error(parsed, key, "actions/checkout step contains unsupported key #{key.value.inspect}")
    end

    with = mapping_value(mapping, "with")
    unless with.is_a?(Psych::Nodes::Mapping)
      add_node_error(parsed, uses, "actions/checkout must set only persist-credentials: false")
      return
    end

    mapping_pairs(with).each do |key, _value|
      unless key.is_a?(Psych::Nodes::Scalar) && key.value == "persist-credentials"
        name = key.is_a?(Psych::Nodes::Scalar) ? key.value.inspect : "a non-scalar name"
        add_node_error(parsed, key, "actions/checkout input #{name} is not allowed")
      end
    end

    persist_credentials = mapping_value(with, "persist-credentials")
    return if persist_credentials.is_a?(Psych::Nodes::Scalar) && persist_credentials.value == "false"

    add_node_error(parsed, uses, "actions/checkout must set only persist-credentials: false")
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

  def version_annotation?(parsed, key, value)
    previous_line = key.start_line - 1
    if previous_line >= 0
      current_indent = parsed.lines.fetch(key.start_line, "")[/\A */].length
      text = parsed.lines.fetch(previous_line, "").delete_suffix("\n").delete_suffix("\r")
      match = /\A( *)#(.*)\z/.match(text)
      return true if match && match[1].length == current_indent && version_annotation_text?(match[2])
    end

    line_positions = [[key.start_line, 0], [value.start_line, 0]]
    line_positions << [value.end_line, value.end_column] unless BLOCK_SCALAR_STYLES.include?(value.style)
    line_positions.uniq.any? do |line_number, start_column|
      comment = yaml_comment(parsed.lines.fetch(line_number, ""), start_column)
      comment && version_annotation_text?(comment)
    end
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
    return if SHA_256_IMAGE.match?(image)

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

    RunCommandScanner.new(SHA_256_IMAGE).scan(value.value).each do |message|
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
    @errors << message
  end
end

# GitHub selects workflow files from the checked-out commit. The index and
# worktree are mutable process state, so the repository check parses blobs from
# HEAD first, then requires the real index and the descriptor-pinned worktree
# scan to agree with that commit.
class RepositoryWorkflowSecurityChecker
  GIT = "/usr/bin/git"
  GIT_PATHSPEC = ":(literal).github"
  SAFE_ENV = {
    "GIT_CONFIG_NOSYSTEM" => "1",
    "GIT_CONFIG_GLOBAL" => "/dev/null",
    "GIT_OPTIONAL_LOCKS" => "0",
    "GIT_NO_REPLACE_OBJECTS" => "1",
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

  attr_reader :errors

  def initialize(root)
    @root = Pathname(root).expand_path
    @errors = []
  end

  def check
    pin_repository_root
    return errors unless prepare_repository

    sources = committed_yaml_sources
    local_actions = []
    if sources
      committed_checker = WorkflowSecurityChecker.new(@root, repository_directory: method(:committed_directory?))
      committed_checker.check_sources(sources)
      validate_committed_local_actions(committed_checker)
      errors.concat(committed_checker.errors)
      local_actions = committed_checker.local_action_references
    end

    check_index_agreement(local_actions)
    worktree_checker = WorkflowSecurityChecker.new(@root, repository_directory: method(:committed_directory?))
    errors.concat(worktree_checker.check)
    compare_worktree_sources(sources, worktree_checker.scanned_sources) if sources
    validate_repository_root
    errors.uniq!
    errors
  rescue SystemCallError => error
    errors << "repository could not be inspected safely: #{error.message}"
    errors
  ensure
    @root_directory&.close
  end

  private

  def pin_repository_root
    root_lstat = @root.lstat
    if root_lstat.symlink?
      errors << "repository root is a symlink"
      return
    end
    unless root_lstat.directory?
      errors << "repository root is not a directory"
      return
    end

    @root_directory = Dir.open(@root.to_s)
    @root_fingerprint = fingerprint(directory_stat(@root_directory))
    errors << "repository root changed while it was opened" unless fingerprint(root_lstat) == @root_fingerprint
  end

  def prepare_repository
    return false unless @root_directory && errors.empty?
    unless File.executable?(GIT)
      errors << "trusted Git executable is unavailable at #{GIT}"
      return false
    end

    git_dir_output, status = initial_git("rev-parse", "--absolute-git-dir")
    return git_failure("locate Git directory", git_dir_output, status) unless status.success?

    @git_dir = Pathname(git_dir_output.chomp).expand_path
    head_output, status = git("rev-parse", "--verify", "HEAD^{commit}")
    return git_failure("resolve HEAD commit", head_output, status) unless status.success?

    @head = head_output.chomp
    unless /\A[0-9a-f]{40,64}\z/.match?(@head)
      errors << "Git returned an invalid HEAD object name"
      return false
    end
    true
  end

  def committed_yaml_sources
    output, status = git("ls-tree", "-r", "-z", "--full-tree", @head, "--", GIT_PATHSPEC)
    return git_failure("read the HEAD .github tree", output, status) unless status.success?

    sources = []
    output.split("\0", -1).each do |record|
      next if record.empty?

      match = /\A([0-7]{6}) ([a-z]+) ([0-9a-f]{40,64})\t(.*)\z/m.match(record)
      unless match
        errors << "HEAD contains an unparseable .github tree entry"
        next
      end

      mode, type, object, path = match.captures
      unless path == ".github" || path.start_with?(".github/")
        errors << "HEAD returned an entry outside .github: #{path.dump}"
        next
      end
      unless type == "blob" && %w[100644 100755].include?(mode)
        errors << "#{path.dump} has unsupported Git mode #{mode} and type #{type}"
        next
      end
      next unless path.end_with?(".yaml", ".yml")

      source = read_blob(object, path)
      next unless source

      components = path.split("/", -1)
      sources << WorkflowSecurityChecker::SourceFile.new(
        path: @root.join(path),
        label: path,
        source: source,
        workflow: components.length == 3 && components[0] == ".github" && components[1] == "workflows"
      )
    end
    sources.sort_by { |source| source.label.b }
  end

  def read_blob(object, path)
    size_output, status = git("cat-file", "-s", object)
    return git_failure("read #{path.dump} blob size", size_output, status) unless status.success?

    size = Integer(size_output, 10)
    if size > WorkflowSecurityChecker::MAX_SOURCE_BYTES
      return "x" * (WorkflowSecurityChecker::MAX_SOURCE_BYTES + 1)
    end

    output, status = git("cat-file", "blob", object)
    return git_failure("read #{path.dump} from HEAD", output, status) unless status.success?
    unless output.bytesize == size
      errors << "#{path.dump} changed while its HEAD blob was read"
      return
    end
    output
  rescue ArgumentError
    errors << "Git returned an invalid blob size for #{path.dump}"
    nil
  end

  def committed_directory?(path)
    return true if path == "."

    @committed_directories ||= {}
    return @committed_directories.fetch(path) if @committed_directories.key?(path)

    output, status = git("cat-file", "-t", "#{@head}:#{path}")
    @committed_directories[path] = status.success? && output == "tree\n"
  end

  def validate_committed_local_actions(checker)
    checked_paths = {}
    index = 0
    while index < checker.local_action_references.length
      action = checker.local_action_references.fetch(index)
      index += 1
      next if checked_paths[action.path]

      checked_paths[action.path] = true
      label = action.path.empty? ? "$/" : "$/#{action.path}"
      unless action.path.empty?
        entry = head_tree_entry(action.path)
        if entry.nil?
          errors << "#{action.label}:#{action.line} local action #{label} does not exist in the workflow commit"
          next
        end
        unless entry[0] == "040000" && entry[1] == "tree"
          errors << "#{action.label}:#{action.line} local action #{label} is not a directory in the workflow commit"
          next
        end
      end

      entries = head_tree_entries(action.path)
      next unless entries

      entries.each do |mode, type, _object, path|
        if mode == "120000"
          errors << "#{action.label}:#{action.line} local action #{label} contains symlink #{path.dump}"
        elsif mode == "160000" || type == "commit"
          errors << "#{action.label}:#{action.line} local action #{label} contains nested repository #{path.dump}"
        end
      end

      manifests = %w[action.yml action.yaml].each_with_object([]) do |name, found|
        path = action.path.empty? ? name : "#{action.path}/#{name}"
        entry = head_tree_entry(path)
        found << [path, entry] if entry
      end
      if manifests.empty?
        errors << "#{action.label}:#{action.line} local action #{label} has no action.yml or action.yaml in the workflow commit"
      elsif manifests.length > 1
        errors << "#{action.label}:#{action.line} local action #{label} has both action.yml and action.yaml"
      elsif !%w[100644 100755].include?(manifests.first[1][0]) || manifests.first[1][1] != "blob"
        errors << "#{action.label}:#{action.line} local action manifest #{manifests.first[0].dump} is not a regular file"
      else
        manifest_path, manifest_entry = manifests.first
        source = read_blob(manifest_entry[2], manifest_path)
        if source
          checker.check_sources(
            [WorkflowSecurityChecker::SourceFile.new(
              path: @root.join(manifest_path),
              label: manifest_path,
              source: source,
              workflow: false
            )],
            require_workflow: false
          )
        end
      end
    end
  end

  def head_tree_entry(path)
    output, status = git("ls-tree", "-z", @head, "--", literal_pathspec(path))
    return git_failure("inspect #{path.dump} in the workflow commit", output, status) unless status.success?

    records = output.split("\0", -1).reject(&:empty?).each_with_object([]) do |record, parsed|
      entry = parse_tree_entry(record)
      parsed << entry if entry
    end
    records.find { |_mode, _type, _object, candidate| candidate == path }
  end

  def head_tree_entries(path)
    arguments = ["ls-tree", "-r", "-z", "--full-tree", @head]
    arguments.concat(["--", literal_pathspec(path)]) unless path.empty?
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
      errors << "workflow commit contains an unparseable local action tree entry"
      return
    end
    match.captures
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
      errors << "worktree contains untracked files under .github"
    end

    output, status = git("ls-files", "--unmerged", "-z", "--", GIT_PATHSPEC)
    if !status.success?
      git_failure("find unmerged .github entries", output, status)
    elsif !output.empty?
      errors << "Git index contains unmerged entries under .github"
    end

    sparse_output, sparse_status = git("config", "--bool", "--get", "core.sparseCheckout")
    if sparse_status.success? && sparse_output.chomp == "true"
      errors << "sparse checkout is not supported by the workflow security check"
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
        errors << "worktree contains untracked files under local action #{label}"
      end
    end
  end

  def compare_worktree_sources(committed, worktree)
    committed_manifest = committed.to_h { |source| [source.label.b, source.source.b] }
    worktree_manifest = worktree.to_h { |source| [source.label.b, source.source.b] }
    return if committed_manifest == worktree_manifest

    errors << "descriptor-pinned worktree YAML under .github does not match HEAD"
  end

  def check_index_flags(flag, label)
    output, status = git("ls-files", flag, "-z")
    return git_failure("inspect Git index flags", output, status) unless status.success?

    entries = output.split("\0", -1)
    if entries.any? { |entry| !entry.empty? && entry.getbyte(0).between?(97, 122) }
      errors << "Git index uses #{label} entries; a full checkout is required"
    end
    if entries.any? { |entry| entry.start_with?("S ", "s ") }
      errors << "Git index contains skip-worktree entries; sparse checkout is not supported"
    end
  end

  def check_clean_command(message, *arguments)
    output, status = git(*arguments)
    if status.exitstatus == 1
      errors << message
    elsif !status.success?
      git_failure(message, output, status)
    end
  end

  def validate_repository_root
    current = @root.lstat
    opened = directory_stat(@root_directory)
    unless fingerprint(current) == @root_fingerprint && fingerprint(opened) == @root_fingerprint
      errors << "repository root changed or was replaced during workflow security check"
    end
  rescue Errno::ENOENT
    errors << "repository root disappeared during workflow security check"
  end

  def initial_git(*arguments)
    run_git("-C", @root.to_s, *arguments)
  end

  def git(*arguments)
    run_git("--git-dir=#{@git_dir}", "--work-tree=#{@root}", *arguments)
  end

  def run_git(*arguments)
    stdout, stderr, status = Open3.capture3(
      SAFE_ENV,
      GIT,
      "--no-pager",
      *GIT_CONFIG,
      *arguments,
      unsetenv_others: true,
      binmode: true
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
    errors << "could not #{action}: Git exited #{status.exitstatus}#{detail.empty? ? "" : ": #{detail}"}"
    nil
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
