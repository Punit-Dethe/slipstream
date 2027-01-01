import SwiftUI

/// The icon on its paper, exactly like LaunchScreen.storyboard, so nothing jumps on the first frame. Leaves as soon as
/// the home page below is ready, but never flickers.
struct BrandSplashOverlay: View {
    var frozen: Bool = false
    /// Shortly before the end, while the picture still covers everything.
    var onLeaving: () -> Void = {}
    var onFinished: () -> Void

    var body: some View {
        ZStack {
            Color(red: 243 / 255, green: 241 / 255, blue: 238 / 255)
            Image("SplashStar")
        }
        .ignoresSafeArea()
        .allowsHitTesting(!frozen)
        .accessibilityHidden(true)
        .task {
            guard !frozen else { return }
            try? await Task.sleep(for: .milliseconds(300))
            onLeaving()
            try? await Task.sleep(for: .milliseconds(100))
            onFinished()
        }
    }
}
