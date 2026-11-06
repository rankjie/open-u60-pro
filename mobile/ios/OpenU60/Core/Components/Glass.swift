import SwiftUI

// Liquid Glass belongs to the control layer that floats above content: bars, floating
// controls, overlays and buttons. Content cards stay opaque so readings keep their contrast.
// The deployment target predates iOS 26, so each helper falls back to the closest
// pre-glass appearance.

extension View {
    /// Glass behind floating chrome. A tint renders as tinted glass on iOS 26 and as a solid
    /// fill before it, since a tinted material reads as a disabled control.
    @ViewBuilder
    func glassSurface<S: Shape>(_ shape: S, interactive: Bool = false, tint: Color? = nil) -> some View {
        if #available(iOS 26, *) {
            glassEffect(Glass.regular.tint(tint).interactive(interactive), in: shape)
        } else if let tint {
            background(tint, in: shape)
        } else {
            background(.regularMaterial, in: shape)
        }
    }

    @ViewBuilder
    func glassButtonStyle() -> some View {
        if #available(iOS 26, *) {
            buttonStyle(.glass)
        } else {
            buttonStyle(.bordered)
        }
    }

    @ViewBuilder
    func glassProminentButtonStyle() -> some View {
        if #available(iOS 26, *) {
            buttonStyle(.glassProminent)
        } else {
            buttonStyle(.borderedProminent)
        }
    }

    /// Shrinks the glass tab bar while content scrolls down, returning it on scroll up.
    @ViewBuilder
    func tabBarMinimizesOnScroll() -> some View {
        if #available(iOS 26, *) {
            tabBarMinimizeBehavior(.onScrollDown)
        } else {
            self
        }
    }

    /// A status view placed in a toolbar. iOS 26 already seats toolbar items on shared glass,
    /// so the tinted capsule is only drawn on earlier systems.
    @ViewBuilder
    func toolbarItemChrome(tint: Color) -> some View {
        if #available(iOS 26, *) {
            padding(.horizontal, 4)
        } else {
            padding(.horizontal, 10)
                .padding(.vertical, 5)
                .background(tint.opacity(0.12), in: Capsule())
        }
    }

    /// Opaque bar behind bottom controls, only before iOS 26; glass controls float on content.
    @ViewBuilder
    func legacyBarBackground() -> some View {
        if #available(iOS 26, *) {
            self
        } else {
            background(.bar)
        }
    }

    /// Spinner on a glass tile while a screen loads over its existing content.
    func loadingOverlay(_ isLoading: Bool) -> some View {
        overlay {
            if isLoading {
                ProgressView()
                    .controlSize(.large)
                    .frame(width: 72, height: 72)
                    .glassSurface(RoundedRectangle(cornerRadius: 22, style: .continuous))
                    .transition(.scale(scale: 0.8).combined(with: .opacity))
            }
        }
        .animation(.smooth(duration: 0.25), value: isLoading)
    }
}

/// Groups neighbouring glass shapes so iOS 26 renders them in one pass and blends them as
/// they move together.
struct GlassGroup<Content: View>: View {
    var spacing: CGFloat?
    @ViewBuilder var content: Content

    var body: some View {
        if #available(iOS 26, *) {
            GlassEffectContainer(spacing: spacing) { content }
        } else {
            content
        }
    }
}
