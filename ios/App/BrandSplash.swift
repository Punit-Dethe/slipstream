import SwiftUI

private func splashSmootherStep(_ t: CGFloat) -> CGFloat {
    let x = min(1, max(0, t))
    return x * x * x * (x * (x * 6 - 15) + 10)
}

/// Animatable modifier that gently expands the centred soft-edged plate while widening its soft
/// edge inward on all four sides and fading the plain backdrop underneath on the GPU.
private struct SplashPlateDissolveModifier: ViewModifier, Animatable {
    var progress: CGFloat

    var animatableData: CGFloat {
        get { progress }
        set { progress = newValue }
    }

    func body(content: Content) -> some View {
        let p = min(1, max(0, progress))
        let scale = 1 + 0.28 * p
        let plateAlpha = Double(pow(1 - p, 1.55))
        let backdropAlpha = Double(1 - splashSmootherStep(p / 0.78))
        let maskInner = min(1, max(0, 0.85 * (1 - p)))
        let maskOuter = min(1, max(maskInner + 0.05, 1 - 0.14 * p))

        ZStack {
            if backdropAlpha > 0.001 {
                Color(uiColor: .systemGroupedBackground)
                    .opacity(backdropAlpha)
            }
            if plateAlpha > 0.001 {
                content
                    .mask {
                        if p <= 0.001 {
                            Rectangle()
                        } else {
                            EllipticalGradient(
                                stops: Self.maskStops(inner: maskInner, outer: maskOuter),
                                center: .center,
                                startRadiusFraction: 0,
                                endRadiusFraction: 0.525
                            )
                        }
                    }
                    .scaleEffect(scale)
                    .opacity(plateAlpha)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .ignoresSafeArea()
    }

    private static func maskStops(inner: CGFloat, outer: CGFloat) -> [Gradient.Stop] {
        let steps = 8
        var result: [Gradient.Stop] = []
        result.reserveCapacity(steps + 3)
        if inner > 0 {
            result.append(.init(color: .black, location: 0))
        }
        for i in 0...steps {
            let t = CGFloat(i) / CGFloat(steps)
            let loc = min(1, max(0, inner + (outer - inner) * t))
            let alpha = Double(1 - splashSmootherStep(t))
            result.append(.init(color: .black.opacity(alpha), location: loc))
        }
        if outer < 1 {
            result.append(.init(color: .clear, location: 1))
        }
        return result
    }
}

/// Centred soft-edged plate splash overlay shown once on cold start, matching LaunchScreen.storyboard
/// in size, position and background colour on frame 1 and gently expanding away once home is drawn.
struct BrandSplashOverlay: View {
    /// When non-nil, renders a frozen frame for CI screenshots (0.0 = start, 0.35 = mid, 0.70 = late).
    var frozenProgress: CGFloat? = nil
    var onFinished: () -> Void

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var progress: CGFloat = 0
    @State private var reducedAlpha: Double = 1
    @State private var exiting = false

    var body: some View {
        let activeProgress = frozenProgress ?? progress
        Image("SplashPlate")
            .resizable()
            .aspectRatio(contentMode: .fit)
            .frame(width: 290, height: 155)
            .modifier(SplashPlateDissolveModifier(progress: activeProgress))
            .opacity(frozenProgress != nil ? 1 : reducedAlpha)
            .allowsHitTesting(!exiting && frozenProgress == nil)
            .accessibilityHidden(true)
            .task {
                guard frozenProgress == nil else { return }
                // Wait briefly so the home screen renders its first frame underneath.
                try? await Task.sleep(for: .milliseconds(60))
                exiting = true
                if reduceMotion {
                    withAnimation(.easeOut(duration: 0.22)) {
                        reducedAlpha = 0
                    }
                    try? await Task.sleep(for: .milliseconds(240))
                } else {
                    withAnimation(.timingCurve(0.32, 0, 0.24, 1, duration: 0.52)) {
                        progress = 1
                    }
                    try? await Task.sleep(for: .milliseconds(540))
                }
                onFinished()
            }
    }
}
