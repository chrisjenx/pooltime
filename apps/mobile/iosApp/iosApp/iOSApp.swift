import SwiftUI
import UserNotifications
import PooltimeUi
#if canImport(FirebaseMessaging)
import FirebaseCore
import FirebaseMessaging
#endif

@main
struct iOSApp: App {
    @UIApplicationDelegateAdaptor(AppDelegate.self) var appDelegate

    var body: some Scene {
        WindowGroup {
            ComposeView()
                .ignoresSafeArea(.all)
                .onOpenURL { url in
                    if !Incoming.shared.handle(url: url.absoluteString) { _ = DeepLinks.shared.handle(url: url.absoluteString) }
                }
        }
    }
}

/// Keeps notifications out of the way while the app is open, and opens the session on tap
/// (local ones and remote pushes alike: both carry the session id).
final class AppDelegate: NSObject, UIApplicationDelegate, UNUserNotificationCenterDelegate {
    func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil) -> Bool {
        UNUserNotificationCenter.current().delegate = self
        startRemotePush(application)
        return true
    }

    /// Quick actions arrive at the scene, so the app's scenes get a delegate that forwards them.
    func application(_ application: UIApplication, configurationForConnecting connectingSceneSession: UISceneSession, options: UIScene.ConnectionOptions) -> UISceneConfiguration {
        let config = UISceneConfiguration(name: nil, sessionRole: connectingSceneSession.role)
        config.delegateClass = SceneDelegate.self
        return config
    }

    /// Remote push, only in a build made with `POOLTIME_FIREBASE=YES xcodegen generate` and a
    /// GoogleService-Info.plist in the app (docs/push.md). Otherwise this does nothing.
    private func startRemotePush(_ application: UIApplication) {
        #if canImport(FirebaseMessaging)
        guard Bundle.main.path(forResource: "GoogleService-Info", ofType: "plist") != nil else { return }
        FirebaseApp.configure()
        Messaging.messaging().delegate = self
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge]) { granted, _ in
            guard granted else { return }
            DispatchQueue.main.async { application.registerForRemoteNotifications() }
        }
        #endif
    }

    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        #if canImport(FirebaseMessaging)
        Messaging.messaging().apnsToken = deviceToken
        #endif
    }

    /// A background push from the fleet server (`content-available`): a `clear` removes the
    /// session's notification once it no longer waits, or every Finished one when the owner is back
    /// at a view (docs/push.md). iOS throttles these, so it is best effort.
    func application(_ application: UIApplication, didReceiveRemoteNotification userInfo: [AnyHashable: Any], fetchCompletionHandler completionHandler: @escaping (UIBackgroundFetchResult) -> Void) {
        _ = IosNotifier.companion.handleRemote(userInfo: userInfo)
        completionHandler(.noData)
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification, withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
        // Nothing is shown while the app is open (a remote push arriving then, or a local one posted
        // just before the app came forward): the list already shows it, and the app gives its own
        // quiet cue for a session that starts waiting.
        completionHandler([])
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse, withCompletionHandler completionHandler: @escaping () -> Void) {
        let info = response.notification.request.content.userInfo
        if let id = info["session"] as? String,
           let encoded = id.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) {
            _ = DeepLinks.shared.handle(url: "pooltime://session/\(encoded)")
        }
        completionHandler()
    }
}

/// Home-screen quick actions: "New session" and "New chat" open as `pooltime://new/...` links.
final class SceneDelegate: NSObject, UIWindowSceneDelegate {
    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options connectionOptions: UIScene.ConnectionOptions) {
        if let item = connectionOptions.shortcutItem { _ = Self.open(item) }
    }

    func windowScene(_ windowScene: UIWindowScene, performActionFor shortcutItem: UIApplicationShortcutItem, completionHandler: @escaping (Bool) -> Void) {
        completionHandler(Self.open(shortcutItem))
    }

    private static func open(_ item: UIApplicationShortcutItem) -> Bool {
        switch item.type {
        case "dev.pooltime.app.new-session": return Incoming.shared.handle(url: "pooltime://new/session")
        case "dev.pooltime.app.new-chat": return Incoming.shared.handle(url: "pooltime://new/chat")
        default: return false
        }
    }
}

#if canImport(FirebaseMessaging)
extension AppDelegate: MessagingDelegate {
    /// Firebase's token for this device: the shared code registers it with the fleet server.
    func messaging(_ messaging: Messaging, didReceiveRegistrationToken fcmToken: String?) {
        if let token = fcmToken { PushTokens.shared.update(token: token) }
    }
}
#endif

/// Hosts the shared Compose UI (`ui` module, framework `PooltimeUi`).
struct ComposeView: UIViewControllerRepresentable {
    func makeUIViewController(context: Context) -> UIViewController {
        MainViewControllerKt.MainViewController()
    }

    func updateUIViewController(_ uiViewController: UIViewController, context: Context) {}
}
