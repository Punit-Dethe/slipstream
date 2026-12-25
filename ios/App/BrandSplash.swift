import SwiftUI

/// Animatable modifier that streams the splash gradient upward while dissolving its lower edge
/// smoothly on the GPU so the home screen reveals from the bottom up without a hard edge.
private struct SplashDissolveModifier: ViewModifier, Animatable {
    var progress: CGFloat

    var animatableData: CGFloat {
        get { progress }
        set { progress = newValue }
    }

    func body(content: Content) -> some View {
        let p = min(1, max(0, progress))
        GeometryReader { geo in
            content
                .frame(width: geo.size.width, height: geo.size.height)
                .offset(y: -0.36 * geo.size.height * p)
                .clipped()
                .mask {
                    LinearGradient(
                        stops: Self.stops(for: p),
                        startPoint: .top,
                        endPoint: .bottom
                    )
                }
        }
        .ignoresSafeArea()
    }

    private static func stops(for p: CGFloat) -> [Gradient.Stop] {
        let topAlpha = min(1, max(0, 1 - pow(p, 1.65)))
        let opaqueY = max(0, 1 - 2.25 * p)
        let clearY = min(1, max(0, 1 - 0.46 * p))
        if topAlpha <= 0.001 || clearY <= 0.001 {
            return [.init(color: .clear, location: 0), .init(color: .clear, location: 1)]
        }
        if opaqueY >= 0.999 && topAlpha >= 0.999 {
            return [.init(color: .black, location: 0), .init(color: .black, location: 1)]
        }
        let steps = 8
        var result: [Gradient.Stop] = []
        result.reserveCapacity(steps + 3)
        if opaqueY > 0 {
            result.append(.init(color: .black.opacity(topAlpha), location: 0))
        }
        for i in 0...steps {
            let t = CGFloat(i) / CGFloat(steps)
            let y = min(1, max(0, opaqueY + (clearY - opaqueY) * t))
            let s = 1 - t * t * (3 - 2 * t)
            result.append(.init(color: .black.opacity(min(1, max(0, topAlpha * s))), location: y))
        }
        if clearY < 1 {
            result.append(.init(color: .clear, location: 1))
        }
        return result
    }
}

/// Full-screen gradient splash overlay shown once on cold start, matching LaunchScreen.storyboard
/// on frame 1 and streaming smoothly off-screen while the home screen loads underneath.
struct BrandSplashOverlay: View {
    /// When non-nil, renders a frozen frame for CI screenshots (0.0 = start, 0.5 = mid-exit).
    var frozenProgress: CGFloat? = nil
    var onFinished: () -> Void

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var progress: CGFloat = 0
    @State private var reducedAlpha: Double = 1
    @State private var exiting = false

    var body: some View {
        let activeProgress = frozenProgress ?? progress
        Image("SplashGradient")
            .resizable()
            .scaledToFill()
            .modifier(SplashDissolveModifier(progress: activeProgress))
            .opacity(frozenProgress != nil ? 1 : reducedAlpha)
            .allowsHitTesting(!exiting && frozenProgress == nil)
            .accessibilityHidden(true)
            .task {
                guard frozenProgress == nil else { return }
                // Wait briefly so the home screen renders its first frame underneath.
                try? await Task.sleep(for: .milliseconds(80))
                exiting = true
                if reduceMotion {
                    withAnimation(.easeOut(duration: 0.28)) {
                        reducedAlpha = 0
                    }
                    try? await Task.sleep(for: .milliseconds(300))
                } else {
                    withAnimation(.easeInOut(duration: 0.50)) {
                        progress = 1
                    }
                    try? await Task.sleep(for: .milliseconds(520))
                }
                onFinished()
            }
    }
}
