import Foundation
import WidgetKit

@_cdecl("modelswitcher_sync_widget_state")
public func modelswitcher_sync_widget_state(_ jsonPtr: UnsafePointer<CChar>?) {
    guard let jsonPtr else { return }
    let json = String(cString: jsonPtr)
    if let defaults = UserDefaults(suiteName: "group.com.agent.model.switcher") {
        defaults.set(json, forKey: "modelswitcher_widget_state_v1")
    }
    WidgetCenter.shared.reloadAllTimelines()
}

private final class NotificationObserverHolder: @unchecked Sendable {
    let lock = NSLock()
    var token: NSObjectProtocol?
}

private let observerHolder = NotificationObserverHolder()

@_cdecl("modelswitcher_start_widget_refresh_listener")
public func modelswitcher_start_widget_refresh_listener(_ callback: @escaping @convention(c) () -> Void) {
    observerHolder.lock.lock()
    defer { observerHolder.lock.unlock() }
    if observerHolder.token != nil {
        return
    }
    observerHolder.token = DistributedNotificationCenter.default().addObserver(
        forName: Notification.Name("com.agent.model.switcher.refreshQuotas"),
        object: nil,
        queue: nil
    ) { _ in
        callback()
    }
}
