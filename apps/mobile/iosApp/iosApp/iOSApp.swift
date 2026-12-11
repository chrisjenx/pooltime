import SwiftUI
import PooltimeUi

@main
struct iOSApp: App {
    var body: some Scene {
        WindowGroup {
            ComposeView()
                .ignoresSafeArea(.all)
                .onOpenURL { url in _ = DeepLinks.shared.handle(url: url.absoluteString) }
        }
    }
}

/// Hosts the shared Compose UI (`ui` module, framework `PooltimeUi`).
struct ComposeView: UIViewControllerRepresentable {
    func makeUIViewController(context: Context) -> UIViewController {
        MainViewControllerKt.MainViewController()
    }

    func updateUIViewController(_ uiViewController: UIViewController, context: Context) {}
}
