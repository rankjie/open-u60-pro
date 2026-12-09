import Network
import SwiftUI
import WebKit

struct PandaWebView: View {
  let client: AgentClient
  let session: PandaWebSession
  private var server: PandaWebServer { session.server }
  @Environment(\.colorScheme) private var colorScheme
  @Environment(\.scenePhase) private var scenePhase
  @State private var presented = false

  var body: some View {
    Group {
      if let error = server.error {
        ContentUnavailableView {
          Label("PandaFan", systemImage: "exclamationmark.triangle")
        } description: {
          Text(error)
        } actions: {
          Button("Retry") {
            session.stop()
            server.start(client: client)
          }
        }
      } else if let url = server.url, let stylesheet = server.stylesheet {
        PandaBrowser(
          session: session, url: url, stylesheet: stylesheet, appearance: colorScheme,
          onLoad: { [weak session] in
            session?.server.loading = false
            session?.applyVisibility()
          },
          onError: { [weak server = session.server] error in
            server?.error = error
            server?.loading = false
          }
        )
        .id(session.id)
        .overlay { if server.loading { ProgressView().controlSize(.large) } }
      } else {
        ProgressView()
      }
    }
    .navigationTitle("PandaFan")
    .navigationBarTitleDisplayMode(.inline)
    .background(Color(uiColor: .systemGroupedBackground))
    .toolbar {
      ToolbarItem(placement: .topBarTrailing) {
        Menu {
          Button("Connection", systemImage: "network") { session.navigate(to: "home") }
          Button("Account", systemImage: "person.crop.circle") { session.navigate(to: "account") }
          Button("Settings", systemImage: "slider.horizontal.3") { session.navigate(to: "settings") }
          Button("Help", systemImage: "questionmark.circle") { session.navigate(to: "help") }
        } label: {
          Image(systemName: "ellipsis.circle")
        }
        .accessibilityLabel("PandaFan menu")
        .disabled(server.loading)
      }
    }
    .task { server.start(client: client) }
    .onAppear {
      presented = true
      session.setActive(scenePhase == .active)
    }
    .onDisappear {
      presented = false
      session.setActive(false)
    }
    .onChange(of: scenePhase) { _, phase in session.setActive(presented && phase == .active) }
  }
}

/// Each router keeps one live page; its in-memory browser store never crosses devices.
@Observable @MainActor
final class PandaWebSession {
  let id = UUID()
  let server = PandaWebServer()
  private var active = false
  @ObservationIgnored fileprivate var webView: WKWebView?
  @ObservationIgnored fileprivate var coordinator: PandaBrowser.Coordinator?

  func navigate(to tab: String) {
    guard let webView else {
      server.error = "The PandaFan page is not ready."
      return
    }
    Task {
      do {
        // Use Nuxt's router so tab changes retain the document and bootstrap.
        _ = try await webView.callAsyncJavaScript(
          "await window.openu60NavigateToTab(tab)", arguments: ["tab": tab],
          in: nil, in: .page)
      } catch {
        server.error = error.localizedDescription
      }
    }
  }

  func setActive(_ active: Bool) {
    self.active = active
    applyVisibility()
  }
  func applyVisibility() {
    webView?.evaluateJavaScript("window.openu60PandaSetActive?.(\(active ? "true" : "false"))")
  }
  func stop() {
    setActive(false)
    webView?.stopLoading()
    webView = nil
    coordinator = nil
    server.stop()
  }
}

private struct PandaBrowser: UIViewRepresentable {
  let session: PandaWebSession
  let url: URL
  let stylesheet: String
  let appearance: ColorScheme
  let onLoad: () -> Void
  let onError: (String) -> Void

  func makeCoordinator() -> Coordinator {
    if let coordinator = session.coordinator { return coordinator }
    let coordinator = Coordinator(onLoad: onLoad, onError: onError)
    session.coordinator = coordinator
    return coordinator
  }

  func makeUIView(context: Context) -> WKWebView {
    if let view = session.webView { return view }
    let config = WKWebViewConfiguration()
    // Account state belongs to RouterPanda on the selected U60. A new
    // presentation must not inherit another router's browser storage.
    config.websiteDataStore = .nonPersistent()
    config.userContentController.addUserScript(
      WKUserScript(
        source: """
          (() => {
            let active = true;
            const waiting = [];
            window.openu60WaitUntilVisible = () => active ? Promise.resolve() : new Promise(resolve => waiting.push(resolve));
            window.openu60PandaSetActive = value => {
              active = value;
              if (active) waiting.splice(0).forEach(resolve => resolve());
            };
          })();
          """, injectionTime: .atDocumentStart, forMainFrameOnly: true))
    let css = (try? JSONEncoder().encode(stylesheet)).flatMap { String(data: $0, encoding: .utf8) } ?? "\"\""
    config.userContentController.addUserScript(
      WKUserScript(
        source: """
          document.documentElement.dataset.openu60Embedded = 'true';
          document.documentElement.dataset.openu60Appearance = '\(appearance == .dark ? "dark" : "light")';
          const style = document.createElement('style');
          style.textContent = \(css);
          document.head.appendChild(style);
          """, injectionTime: .atDocumentEnd, forMainFrameOnly: true))
    let view = WKWebView(frame: .zero, configuration: config)
    view.isOpaque = false
    view.backgroundColor = .systemGroupedBackground
    view.scrollView.backgroundColor = .systemGroupedBackground
    view.scrollView.contentInsetAdjustmentBehavior = .never
    view.scrollView.keyboardDismissMode = .interactive
    view.navigationDelegate = context.coordinator
    session.webView = view
    view.load(URLRequest(url: url))
    return view
  }

  func updateUIView(_ view: WKWebView, context: Context) {
    let scheme = appearance == .dark ? "dark" : "light"
    view.evaluateJavaScript("document.documentElement.dataset.openu60Appearance = '\(scheme)'")
  }

  final class Coordinator: NSObject, WKNavigationDelegate {
    let onLoad: () -> Void
    let onError: (String) -> Void
    init(onLoad: @escaping () -> Void, onError: @escaping (String) -> Void) {
      self.onLoad = onLoad
      self.onError = onError
    }
    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) { onLoad() }
    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
      if (error as NSError).code != NSURLErrorCancelled { onError(error.localizedDescription) }
    }
    func webView(
      _ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!,
      withError error: Error
    ) {
      if (error as NSError).code != NSURLErrorCancelled { onError(error.localizedDescription) }
    }
  }
}

/// A loopback origin lets the unchanged RouterPanda bootstrap use synchronous
/// XHR. RPC still uses AgentClient, including its P2P and relay transports.
@Observable @MainActor
final class PandaWebServer {
  private(set) var url: URL?
  var error: String?
  var loading = true
  private(set) var stylesheet: String?
  @ObservationIgnored private var transport: PandaHTTPTransport?

  func start(client: AgentClient) {
    guard transport == nil else { return }
    error = nil
    guard let assets = Bundle.main.url(forResource: "RouterPanda", withExtension: nil),
      FileManager.default.fileExists(atPath: assets.appendingPathComponent("index.html").path)
    else {
      error = "The PandaFan page is missing. Reinstall OpenU60."
      return
    }
    do {
      guard let style = Bundle.main.url(forResource: "PandaEmbedded", withExtension: "css") else {
        throw CocoaError(.fileNoSuchFile)
      }
      stylesheet = try String(contentsOf: style, encoding: .utf8)
      loading = true
      let server = PandaHTTPTransport(
        assets: assets,
        rpc: { [weak client] body in
          guard let client else { throw AgentError.serverUnreachable }
          return try await client.pandaRPC(body)
        },
        onReady: { [weak self] url in
          Task { @MainActor [weak self] in
            guard let self, self.transport != nil else { return }
            self.url = url
          }
        },
        onError: { [weak self] message in
          Task { @MainActor [weak self] in
            guard let self else { return }
            self.stop()
            self.error = message
          }
        }
      )
      self.transport = server
      try server.start()
    } catch {
      self.stop()
      self.error = error.localizedDescription
    }
  }

  func stop() {
    transport?.stop()
    transport = nil
    url = nil
  }
}

/// Runs the loopback listener, socket I/O and static asset reads off the main thread.
private final class PandaHTTPTransport: @unchecked Sendable {
  private let queue = DispatchQueue(label: "com.openu60.panda-web", qos: .userInitiated)
  private let assets: URL
  private let rpc: @Sendable (Data) async throws -> Data
  private let onReady: @Sendable (URL) -> Void
  private let onError: @Sendable (String) -> Void
  private var listener: NWListener?
  private var connections: [UUID: NWConnection] = [:]
  private var tasks: [UUID: Task<Void, Never>] = [:]
  private var origin: String?
  private var stopped = false

  init(
    assets: URL,
    rpc: @escaping @Sendable (Data) async throws -> Data,
    onReady: @escaping @Sendable (URL) -> Void,
    onError: @escaping @Sendable (String) -> Void
  ) {
    self.assets = assets
    self.rpc = rpc
    self.onReady = onReady
    self.onError = onError
  }

  func start() throws {
    let parameters = NWParameters.tcp
    parameters.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
    let listener = try NWListener(using: parameters)
    self.listener = listener
    listener.stateUpdateHandler = { [weak self, weak listener] state in
      guard let self, !self.stopped, self.listener === listener else { return }
      switch state {
      case .ready:
        guard let port = listener?.port else { return }
        let origin = "http://127.0.0.1:\(port.rawValue)"
        self.origin = origin
        // A public marker satisfies the renderer's session gate.
        // The authenticated agent supplies the real daemon session.
        if let url = URL(string: "\(origin)/pandafan/#sid=11111111111111111111111111111111") {
          self.onReady(url)
        }
      case .failed(let error):
        self.onError(error.localizedDescription)
      default: break
      }
    }
    listener.newConnectionHandler = { [weak self] connection in
      guard let self, !self.stopped else {
        connection.cancel()
        return
      }
      let id = UUID()
      self.connections[id] = connection
      connection.start(queue: self.queue)
      self.receive(connection, id: id, buffered: Data())
      self.queue.asyncAfter(deadline: .now() + 75) { [weak self, weak connection] in
        guard let self, let connection, self.connections[id] === connection else { return }
        self.finish(id)
      }
    }
    listener.start(queue: queue)
  }

  func stop() {
    queue.async { [self] in
      stopped = true
      listener?.cancel()
      listener = nil
      for task in tasks.values { task.cancel() }
      tasks.removeAll()
      for connection in connections.values { connection.cancel() }
      connections.removeAll()
      origin = nil
    }
  }

  private func finish(_ id: UUID) {
    tasks.removeValue(forKey: id)?.cancel()
    connections.removeValue(forKey: id)?.cancel()
  }

  private func receive(_ connection: NWConnection, id: UUID, buffered: Data) {
    connection.receive(minimumIncompleteLength: 1, maximumLength: 16384) {
      [weak self] bytes, _, ended, failure in
      guard let self, !self.stopped, self.connections[id] != nil else { return }
      var data = buffered
      if let bytes { data.append(bytes) }
      guard failure == nil, data.count <= 73728 else {
        self.finish(id)
        return
      }
      guard let separator = data.range(of: Data("\r\n\r\n".utf8)) else {
        if ended { self.finish(id) } else { self.receive(connection, id: id, buffered: data) }
        return
      }
      guard separator.lowerBound <= 8192,
        let header = String(data: data[..<separator.lowerBound], encoding: .utf8)
      else {
        self.finish(id)
        return
      }
      let rows = header.components(separatedBy: "\r\n")
      let request = rows[0].split(separator: " ")
      guard request.count == 3 else {
        self.finish(id)
        return
      }
      var headers: [String: String] = [:]
      for row in rows.dropFirst() {
        guard let colon = row.firstIndex(of: ":") else {
          self.finish(id)
          return
        }
        headers[row[..<colon].lowercased()] = row[row.index(after: colon)...].trimmingCharacters(
          in: .whitespaces)
      }
      let length: Int
      if let raw = headers["content-length"] {
        guard let parsed = Int(raw), (0...65536).contains(parsed) else {
          self.finish(id)
          return
        }
        length = parsed
      } else {
        length = 0
      }
      guard headers["transfer-encoding"] == nil else {
        self.finish(id)
        return
      }
      let body = Data(data[separator.upperBound...])
      guard body.count >= length else {
        if ended { self.finish(id) } else { self.receive(connection, id: id, buffered: data) }
        return
      }
      let method = String(request[0])
      let path = String(request[1]).components(separatedBy: "?")[0]
      if method == "GET", path.hasPrefix("/pandafan/") {
        do {
          try self.serve(path, connection: connection, id: id)
        } catch {
          self.respond(
            connection, id: id, status: 502, type: "application/json",
            data: Data("{\"error\":{\"code\":0,\"message\":\"U60 request failed\"}}".utf8))
        }
      } else if method == "POST", path == "/ubus" {
        guard headers["origin"] == self.origin,
          headers["content-type"]?.hasPrefix("application/json") == true
        else {
          self.respond(connection, id: id, status: 403, type: "text/plain", data: Data())
          return
        }
        let payload = Data(body.prefix(length))
        let rpc = self.rpc
        self.tasks[id] = Task { [weak self] in
          do {
            let value = try await rpc(payload)
            guard !Task.isCancelled else { return }
            self?.queue.async { [weak self] in
              guard let self, !self.stopped, self.connections[id] != nil else { return }
              self.respond(connection, id: id, status: 200, type: "application/json", data: value)
            }
          } catch {
            guard !Task.isCancelled else { return }
            self?.queue.async { [weak self] in
              guard let self, !self.stopped, self.connections[id] != nil else { return }
              self.respond(
                connection, id: id, status: 502, type: "application/json",
                data: Data("{\"error\":{\"code\":0,\"message\":\"U60 request failed\"}}".utf8))
            }
          }
        }
      } else {
        self.respond(connection, id: id, status: 404, type: "text/plain", data: Data())
      }
    }
  }

  private func serve(_ path: String, connection: NWConnection, id: UUID) throws {
    guard
      let decoded = String(path.dropFirst("/pandafan/".count)).removingPercentEncoding,
      !decoded.split(separator: "/").contains(".."), !decoded.contains("\\")
    else {
      respond(connection, id: id, status: 404, type: "text/plain", data: Data())
      return
    }
    let file = assets.appendingPathComponent(decoded.isEmpty ? "index.html" : decoded)
    var directory: ObjCBool = false
    let exists = FileManager.default.fileExists(atPath: file.path, isDirectory: &directory)
    let target: URL
    if exists && !directory.boolValue {
      target = file
    } else if file.pathExtension.isEmpty {
      target = assets.appendingPathComponent("index.html")
    } else {
      respond(connection, id: id, status: 404, type: "text/plain", data: Data())
      return
    }
    let mime = [
      "html": "text/html; charset=utf-8", "js": "text/javascript", "css": "text/css",
      "json": "application/json", "svg": "image/svg+xml", "png": "image/png", "webp": "image/webp",
      "woff2": "font/woff2", "woff": "font/woff", "ico": "image/x-icon", "wasm": "application/wasm",
    ]
    respond(
      connection, id: id, status: 200,
      type: mime[target.pathExtension] ?? "application/octet-stream",
      data: try Data(contentsOf: target),
      cache: path.contains("/_nuxt/") ? "public, max-age=31536000, immutable" : "no-cache")
  }

  private func respond(
    _ connection: NWConnection, id: UUID, status: Int, type: String, data: Data,
    cache: String = "no-store"
  ) {
    let header =
      "HTTP/1.1 \(status) Response\r\nContent-Type: \(type)\r\nContent-Length: \(data.count)\r\nCache-Control: \(cache)\r\nConnection: close\r\n\r\n"
    connection.send(
      content: Data(header.utf8) + data,
      completion: .contentProcessed { [weak self] _ in
        self?.finish(id)
      })
  }
}
