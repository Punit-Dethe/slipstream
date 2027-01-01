import SwiftUI

/// Still "Rising glow" cold-start splash, pixel-matched to LaunchScreen.storyboard so there is
/// no jump or fade-in on frame 1. Leaves directly once home has loaded and at least 500 ms have
/// elapsed so it never flickers.
struct BrandSplashOverlay: View {
    var frozen: Bool = false
    /// Shortly before the end, while the picture still covers everything.
    var onLeaving: () -> Void = {}
    var onFinished: () -> Void

    private static let wordmarkAspect: CGFloat = 477.7 / 93.8

    var body: some View {
        GeometryReader { geo in
            let w = geo.size.width
            let h = geo.size.height
            let wordWidth = min(min(w, h) * 0.56, 240)
            let wordHeight = wordWidth / Self.wordmarkAspect

            ZStack(alignment: .bottom) {
                Color.black
                Image("SplashGlow")
                    .resizable()
                    .frame(width: w, height: h * 0.47)
                Image("SplashWordmark")
                    .resizable()
                    .aspectRatio(contentMode: .fit)
                    .frame(width: wordWidth, height: wordHeight)
                    .position(x: w * 0.5, y: h * 0.419)
            }
        }
        .ignoresSafeArea()
        .allowsHitTesting(!frozen)
        .accessibilityHidden(true)
        .task {
            guard !frozen else { return }
            try? await Task.sleep(for: .milliseconds(400))
            onLeaving()
            try? await Task.sleep(for: .milliseconds(100))
            onFinished()
        }
    }
}
