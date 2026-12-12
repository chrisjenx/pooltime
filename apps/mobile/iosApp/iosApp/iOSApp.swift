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
                .onOpenURL { url in _ = DeepLinks.shared.handle(url: url.absoluteString) }
        }
    }
}

/// Shows "session waiting" notifications while the app is open, and opens the session on tap
/// (local ones and remote pushes alike: both carry the session id).
final class AppDelegate: NSObject, UIApplicationDelegate, UNUserNotificationCenterDelegate {
    func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil) -> Bool {
        UNUserNotificationCenter.current().delegate = self
        startRemotePush(application)
        return true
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

    func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification, withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
        // A remote push (it carries "event") while the app is open is not shown: the app raises its
        // own notification for a session that starts waiting.
        if notification.request.content.userInfo["event"] != nil {
            completionHandler([])
        } else {
            completionHandler([.banner, .sound])
        }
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
