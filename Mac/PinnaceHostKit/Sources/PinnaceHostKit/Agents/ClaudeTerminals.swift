import Darwin
import Foundation
import PinnaceCore
import PinnaceProtocol

/// The `claude` processes Pinnace runs, each on a pseudo-terminal the Host holds. The screen is never read: a thread's
/// items come from its transcript, and the terminal takes only the phone's prompts and Esc.
actor ClaudeTerminals {
  private var terminals: [String: Terminal] = [:]
  /// Whether a client watches each session; one no client has opened yet isn't here.
  private var watched: [String: Bool] = [:]

  /// The `claude` process of each session the Host holds. It is the process in the session's registry entry: `zsh`
  /// replaces itself with `claude`.
  var pids: [String: pid_t] { terminals.mapValues(\.pid) }

  /// The folder a held session's `claude` runs in, and the permission mode it was started in (nil when none was asked).
  func launch(of id: String) -> (folder: String, mode: String?)? {
    terminals[id].map { ($0.folder, $0.mode) }
  }

  /// Runs `zsh -l` in `folder` with `claudeArguments`, which replaces itself with `claude`. The terminal is kept under
  /// `id` until its process exits. `posix_spawn` rather than `forkpty`, which is unsafe in a multithreaded process.
  func spawn(_ id: String, folder: String, mode: String?, claudeArguments: [String]) throws -> pid_t {
    guard terminals[id] == nil else { throw AgentError.ActionFailed(detail: "Claude is already running this session") }
    let master = posix_openpt(O_RDWR | O_NOCTTY | O_CLOEXEC)
    guard master >= 0, grantpt(master) == 0, unlockpt(master) == 0 else {
      close(master)
      throw AgentError.ActionFailed(detail: "Couldn't open a terminal for Claude")
    }
    let slave = open(String(cString: ptsname(master)), O_RDWR | O_NOCTTY | O_CLOEXEC)
    guard slave >= 0 else {
      close(master)
      throw AgentError.ActionFailed(detail: "Couldn't open a terminal for Claude")
    }
    var size = winsize(ws_row: 40, ws_col: 120, ws_xpixel: 0, ws_ypixel: 0)
    _ = ioctl(master, TIOCSWINSZ, &size)

    var actions: posix_spawn_file_actions_t? = nil
    posix_spawn_file_actions_init(&actions)
    defer { posix_spawn_file_actions_destroy(&actions) }
    for descriptor in Int32(0)...2 {
      posix_spawn_file_actions_adddup2(&actions, slave, descriptor)
    }
    posix_spawn_file_actions_addchdir_np(&actions, folder)
    var attributes: posix_spawnattr_t? = nil
    posix_spawnattr_init(&attributes)
    defer { posix_spawnattr_destroy(&attributes) }
    // A child keeps the spawning thread's blocked signals (a Swift concurrency thread blocks them) and the Host's ignored
    // SIGTERM (`PinnaceHostApp`), and then wouldn't exit when asked (`stop`).
    var signals = sigset_t()
    sigfillset(&signals)
    posix_spawnattr_setsigdefault(&attributes, &signals)
    sigemptyset(&signals)
    posix_spawnattr_setsigmask(&attributes, &signals)
    posix_spawnattr_setflags(&attributes, Int16(POSIX_SPAWN_SETSID | POSIX_SPAWN_SETSIGDEF | POSIX_SPAWN_SETSIGMASK))

    let argv = (["/bin/zsh", "-l", "-c", "exec claude \"$@\"", "zsh"] + claudeArguments).map { strdup($0) } + [nil]
    let environment = [
      "HOME=\(NSHomeDirectory())", "USER=\(NSUserName())", "LOGNAME=\(NSUserName())", "SHELL=/bin/zsh",
      "TERM=xterm-256color", "PATH=/usr/bin:/bin:/usr/sbin:/sbin",
    ]
    let envp = environment.map { strdup($0) } + [nil]
    var pid: pid_t = 0
    let spawned = posix_spawn(&pid, "/bin/zsh", &actions, &attributes, argv, envp)
    argv.forEach { free($0) }
    envp.forEach { free($0) }
    close(slave)
    guard spawned == 0 else {
      close(master)
      throw AgentError.ActionFailed(detail: "Couldn't start Claude")
    }

    // The reader owns `master`; writes go through a duplicate, so the two never race over one descriptor.
    terminals[id] = Terminal(pid: pid, writer: fcntl(master, F_DUPFD_CLOEXEC, 0), folder: folder, mode: mode)
    DispatchQueue.global().async { Self.drain(master) }
    let child = pid
    DispatchQueue.global().async { [self] in
      var status: Int32 = 0
      waitpid(child, &status, 0)
      Task { await self.exited(id, child) }
    }
    return pid
  }

  /// Notes whether any client watches a session; a held one nobody watches is given back (`ClaudePlugin.keep`).
  func setWatched(_ id: String, _ isWatched: Bool) { watched[id] = isWatched }

  /// A session the Host has just started counts as watched until the client that asked for it has opened and left it.
  func isWatched(_ id: String) -> Bool { watched[id] ?? true }

  /// Types `text` into the session's terminal, as keys pressed one after another.
  func type(_ text: String, into id: String) throws {
    guard let terminal = terminals[id] else { throw AgentError.ReadOnly }
    var rest = Array(text.utf8)[...]
    while !rest.isEmpty {
      let sent = rest.withUnsafeBytes { write(terminal.writer, $0.baseAddress, $0.count) }
      guard sent > 0 else { throw AgentError.ActionFailed(detail: "Claude's terminal has closed") }
      rest = rest.dropFirst(sent)
    }
  }

  /// Asks the process to exit; its terminal is forgotten when the process is reaped.
  func stop(_ id: String) {
    guard let terminal = terminals[id] else { return }
    kill(terminal.pid, SIGTERM)
  }

  /// Claude writes to its terminal all the time, so its output is read and dropped to keep it from filling. The reader
  /// ends when the last holder of the terminal's child side closes it.
  private nonisolated static func drain(_ master: Int32) {
    var buffer = [UInt8](repeating: 0, count: 4096)
    while buffer.withUnsafeMutableBytes({ read(master, $0.baseAddress, $0.count) }) > 0 {}
    close(master)
  }

  private func exited(_ id: String, _ pid: pid_t) {
    guard let terminal = terminals[id], terminal.pid == pid else { return }
    close(terminal.writer)
    terminals[id] = nil
  }
}

private struct Terminal {
  let pid: pid_t
  let writer: Int32
  let folder: String
  let mode: String?
}
