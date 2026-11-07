import SwiftUI

/// A secure field with an eye button that shows the text. Swapping between the secure and plain
/// field moves the keyboard focus across, so revealing mid-typing keeps the keyboard up.
struct PasswordField<Focus: Hashable>: View {
    private let title: String
    @Binding private var text: String
    private let focus: FocusState<Focus?>.Binding?
    private let focusValue: Focus?
    @State private var revealed = false
    @FocusState private var ownFocus: Bool

    init(_ title: String, text: Binding<String>, focus: FocusState<Focus?>.Binding, equals value: Focus) {
        self.title = title
        _text = text
        self.focus = focus
        focusValue = value
    }

    var body: some View {
        HStack(spacing: 8) {
            Group {
                if revealed {
                    focused(TextField(title, text: $text))
                } else {
                    focused(SecureField(title, text: $text))
                }
            }
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            Button(revealed ? "Hide" : "Show", systemImage: revealed ? "eye.slash" : "eye", action: toggle)
                .labelStyle(.iconOnly)
                .buttonStyle(.borderless)
                .foregroundStyle(.secondary)
                .contentTransition(.symbolEffect(.replace))
                .accessibilityLabel(revealed ? "Hide password" : "Show password")
        }
    }

    @ViewBuilder
    private func focused(_ field: some View) -> some View {
        if let focus, let focusValue {
            field.focused(focus, equals: focusValue)
        } else {
            field.focused($ownFocus)
        }
    }

    private func toggle() {
        let hadFocus = focus.map { $0.wrappedValue == focusValue } ?? ownFocus
        revealed.toggle()
        guard hadFocus else { return }
        // The new field exists from the next update on.
        Task { @MainActor in
            if let focus { focus.wrappedValue = focusValue } else { ownFocus = true }
        }
    }
}

extension PasswordField where Focus == Bool {
    init(_ title: String, text: Binding<String>) {
        self.title = title
        _text = text
        focus = nil
        focusValue = nil
    }
}
