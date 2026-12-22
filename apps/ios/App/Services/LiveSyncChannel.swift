import Foundation

/// What the Worker sends over the live channel, as far as the phone needs it.
enum LiveSyncMessage: Equatable, Sendable {
    /// Fresh numbers of another device.
    case usage(itemJSON: String)
    /// Another device's upload was stored and can be pulled.
    case stored
    case other

    init(_ text: String) {
        guard let json = try? JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any] else {
            self = .other
            return
        }
        switch json["type"] as? String {
        case "sync_update":
            self = .stored
        case "usage":
            guard let item = json["item"] as? [String: Any],
                  let data = try? JSONSerialization.data(withJSONObject: item) else {
                self = .other
                return
            }
            self = .usage(itemJSON: String(decoding: data, as: UTF8.self))
        default:
            self = .other
        }
    }
}

/// One connection to the Worker's live channel. It tells the other devices that somebody is looking, which is
/// what makes them send their numbers right away.
@MainActor
final class LiveSyncChannel {
    private static let pingInterval: Duration = .seconds(30)
    private static let idleTimeout: Duration = .seconds(70)

    private let socket: URLSessionWebSocketTask
    private var lastHeard = ContinuousClock.now

    init(session: URLSession, request: URLRequest) {
        socket = session.webSocketTask(with: request)
    }

    /// `nil` for an address that cannot carry a WebSocket.
    static func request(workerURL: String, deviceId: String, token: String) -> URLRequest? {
        guard let base = URL(string: workerURL),
              var components = URLComponents(
                  url: base.appendingPathComponent("v1/sync/live"), resolvingAgainstBaseURL: false
              ) else { return nil }
        switch components.scheme?.lowercased() {
        case "https": components.scheme = "wss"
        case "http": components.scheme = "ws"
        default: return nil
        }
        components.queryItems = [URLQueryItem(name: "device_id", value: deviceId)]
        guard let url = components.url else { return nil }
        var request = URLRequest(url: url)
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        return request
    }

    /// Returns once the connection is gone or the surrounding task is cancelled.
    func run(onMessage: @MainActor (LiveSyncMessage) async -> Void) async {
        let socket = socket
        let keepAlive = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: Self.pingInterval)
                guard !Task.isCancelled, let self else { return }
                if ContinuousClock.now - self.lastHeard > Self.idleTimeout {
                    socket.cancel(with: .goingAway, reason: nil)
                    return
                }
                try? await socket.send(.string("ping"))
            }
        }
        await withTaskCancellationHandler {
            socket.resume()
            do {
                try await socket.send(.string(#"{"type":"watch","on":true}"#))
                while !Task.isCancelled {
                    let message = try await socket.receive()
                    lastHeard = .now
                    if case .string(let text) = message {
                        let parsed = await Self.parseOffMain(text)
                        await onMessage(parsed)
                    }
                }
            } catch {
                // Offline, refused or closed: the caller decides when to try again.
            }
        } onCancel: {
            socket.cancel(with: .goingAway, reason: nil)
        }
        keepAlive.cancel()
        socket.cancel(with: .goingAway, reason: nil)
    }

    private nonisolated static func parseOffMain(_ text: String) async -> LiveSyncMessage {
        LiveSyncMessage(text)
    }
}
