import UIKit

/// Keeps the process running for a short while after it would otherwise be
/// suspended, so the mesh can finish what it started.
///
/// iOS suspends an app within seconds of it leaving the screen. Bluetooth can
/// wake it again, but Wi-Fi and internet delivery stop at that moment, and a
/// message sent just before locking the phone would wait for the next launch.
@MainActor
enum MeshBackgroundTime {
    /// iOS allows about 30 seconds in all; stopping early leaves room for the
    /// expiration handler never to be needed.
    private static let holdSeconds: TimeInterval = 25

    private static var identifier = UIBackgroundTaskIdentifier.invalid
    private static var releaseTimer: DispatchWorkItem?

    static func hold() {
        releaseTimer?.cancel()
        if identifier == .invalid {
            identifier = UIApplication.shared.beginBackgroundTask(withName: "CruiseMesh delivery") {
                MainActor.assumeIsolated { release() }
            }
        }
        let timer = DispatchWorkItem { MainActor.assumeIsolated { release() } }
        releaseTimer = timer
        DispatchQueue.main.asyncAfter(deadline: .now() + holdSeconds, execute: timer)
    }

    static func release() {
        releaseTimer?.cancel()
        releaseTimer = nil
        guard identifier != .invalid else { return }
        UIApplication.shared.endBackgroundTask(identifier)
        identifier = .invalid
    }
}
