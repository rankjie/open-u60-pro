import SwiftUI
import UIKit

/// A stable, distinguishable avatar per sender: service short codes and named senders read
/// differently from personal numbers, and the hue follows the number so a thread is recognisable.
struct ContactAvatar: View {
    let number: String
    var name: String? = nil
    var size: CGFloat = 44

    var body: some View {
        Circle()
            .fill(LinearGradient(colors: [hue.opacity(0.75), hue], startPoint: .top, endPoint: .bottom))
            .frame(width: size, height: size)
            .overlay { glyph.foregroundStyle(.white) }
            .accessibilityHidden(true)
    }

    @ViewBuilder private var glyph: some View {
        let letters = number.filter(\.isLetter)
        if let first = name?.first {
            Text(String(first).uppercased())
                .font(.system(size: size * 0.42, weight: .semibold, design: .rounded))
        } else if !letters.isEmpty {
            Text(String(letters.prefix(2)).uppercased())
                .font(.system(size: size * 0.38, weight: .semibold, design: .rounded))
        } else if number.filter(\.isNumber).count <= 6 {
            Image(systemName: "building.2.fill").font(.system(size: size * 0.4))
        } else {
            Image(systemName: "person.fill").font(.system(size: size * 0.46))
        }
    }

    private var hue: Color {
        let palette: [Color] = [.blue, .teal, .indigo, .orange, .pink, .green, .purple, .cyan]
        let sum = number.unicodeScalars.reduce(0) { ($0 &* 31 &+ Int($1.value)) & 0xFFFF }
        return palette[sum % palette.count]
    }
}

/// A detected one-time code, copied with one tap.
struct CodeChip: View {
    let code: String
    @State private var copied = false

    var body: some View {
        Button {
            UIPasteboard.general.string = code
            copied = true
            Task { try? await Task.sleep(for: .seconds(1.5)); copied = false }
        } label: {
            HStack(spacing: 4) {
                Image(systemName: copied ? "checkmark" : "doc.on.doc").imageScale(.small)
                Text(copied ? "Copied" : code).monospacedDigit()
            }
            .font(.footnote.weight(.semibold))
            .padding(.horizontal, 10)
            .padding(.vertical, 5)
            .background(.tint.opacity(0.12), in: .capsule)
            .contentTransition(.symbolEffect(.replace))
        }
        .buttonStyle(.borderless)
        .sensoryFeedback(.success, trigger: copied) { _, new in new }
        .accessibilityLabel(copied ? "Code copied" : "Copy code \(code.map(String.init).joined(separator: " "))")
    }
}

extension SMSConversation {
    /// The service brand from the newest signed incoming message, as in 【京东】.
    var brand: String? {
        messages.last { $0.tag.isIncoming && $0.senderBrand != nil }?.senderBrand
    }
    /// Who the thread is with: the contact saved for the number, else the service brand.
    @MainActor var senderName: String? { ContactDirectory.shared.name(for: number) ?? brand }
    @MainActor var displayName: String { senderName ?? number }
    /// The latest text without the brand signature the title already shows.
    var preview: String {
        // One flowing line: line breaks in the message would leave blank preview rows.
        var text = latestMessage.split(whereSeparator: \.isNewline).joined(separator: " ")
            .trimmingCharacters(in: .whitespaces)
        if let brand {
            for signature in ["【\(brand)】", "[\(brand)]"] {
                if text.hasPrefix(signature) { text = String(text.dropFirst(signature.count)) }
                else if text.hasSuffix(signature) { text = String(text.dropLast(signature.count)) }
            }
        }
        return text
    }
}

// MARK: - Verification code lifetime

/// Supplies whether a code's stated lifetime has run out, redrawing once when it does.
/// Codes without a stated lifetime are never called expired.
struct CodeLifetimeReader<Content: View>: View {
    let message: SMSMessage
    let code: VerificationCode
    @ViewBuilder let content: (_ expired: Bool) -> Content
    @State private var expired: Bool

    init(message: SMSMessage, code: VerificationCode, @ViewBuilder content: @escaping (_ expired: Bool) -> Content) {
        self.message = message
        self.code = code
        self.content = content
        _expired = State(initialValue: code.validity != nil && Date.now >= message.codeExpiry(code))
    }

    var body: some View {
        let expiry = message.codeExpiry(code)
        content(expired)
            .task(id: expiry) {
                guard code.validity != nil, !expired else { return }
                try? await Task.sleep(for: .seconds(expiry.timeIntervalSinceNow))
                if !Task.isCancelled { expired = true }
            }
    }
}

/// A self-updating countdown to a stated expiry, or "Expired"; nothing when the message states no lifetime.
struct CodeLifetimeLabel: View {
    let message: SMSMessage
    let code: VerificationCode
    let expired: Bool

    var body: some View {
        if code.validity != nil {
            let expiry = message.codeExpiry(code)
            if expired {
                Text("Expired")
            } else {
                HStack(spacing: 3) {
                    Image(systemName: "timer")
                    Text(timerInterval: message.date...expiry, countsDown: true)
                        .monospacedDigit()
                        .fixedSize()
                }
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(Text("Expires \(expiry, style: .relative)"))
            }
        }
    }
}

/// Codes the user has copied, kept across launches so a used code reads as done. Keyed by
/// message content hash, which survives read-state changes and inbox reloads.
@Observable @MainActor
final class CopiedCodes {
    static let shared = CopiedCodes()

    private static let defaultsKey = "copied_code_messages"
    /// Old entries fall off; codes are only worth marking for a while.
    private static let limit = 500
    @ObservationIgnored private var order: [String]
    private var keySet: Set<String>

    private init() {
        let saved = UserDefaults.standard.stringArray(forKey: Self.defaultsKey) ?? []
        order = saved
        keySet = Set(saved)
    }

    func contains(_ message: SMSMessage) -> Bool { keySet.contains(message.storageKey) }

    func insert(_ message: SMSMessage) {
        let key = message.storageKey
        guard keySet.insert(key).inserted else { return }
        order.append(key)
        if order.count > Self.limit {
            let overflow = order.count - Self.limit
            for dropped in order.prefix(overflow) { keySet.remove(dropped) }
            order.removeFirst(overflow)
        }
        UserDefaults.standard.set(order, forKey: Self.defaultsKey)
    }
}

/// Copies a code; prominent until the code has been copied once or its stated lifetime ran out.
struct CodeCopyButton: View {
    let message: SMSMessage
    let code: String
    var expired = false
    /// A round icon-only button, for rows.
    var compact = false
    var onCopy: () -> Void = {}
    @State private var justCopied = false

    var body: some View {
        let button = Button {
            UIPasteboard.general.string = code
            withAnimation(.snappy(duration: 0.15)) {
                CopiedCodes.shared.insert(message)
                justCopied = true
            }
            onCopy()
            Task {
                try? await Task.sleep(for: .seconds(0.8))
                withAnimation(.snappy(duration: 0.15)) { justCopied = false }
            }
        } label: {
            Label(justCopied ? "Copied" : "Copy", systemImage: justCopied ? "checkmark" : "doc.on.doc")
                .labelStyle(CopyLabelStyle(compact: compact))
                .contentTransition(.symbolEffect(.replace, options: .speed(2)))
                .font(.subheadline.weight(.semibold))
        }
        .buttonBorderShape(compact ? .circle : .capsule)
        .sensoryFeedback(.success, trigger: justCopied) { _, new in new }
        .accessibilityLabel(justCopied ? "Code copied" : "Copy code")
        if expired || CopiedCodes.shared.contains(message) {
            button.glassButtonStyle()
        } else {
            button.glassProminentButtonStyle()
        }
    }
}

private struct CopyLabelStyle: LabelStyle {
    let compact: Bool

    func makeBody(configuration: Configuration) -> some View {
        if compact {
            configuration.icon.frame(width: 22, height: 22)
        } else {
            HStack(spacing: 6) { configuration.icon; configuration.title }
        }
    }
}

/// A code message's full text, with the code emphasised so its source is plain.
struct CodeMessageText: View {
    let message: SMSMessage
    let code: VerificationCode
    var font: Font = .callout

    var body: some View {
        var text = AttributedString(message.content)
        if let range = text.range(of: code.code) {
            text[range].font = font.weight(.semibold)
            text[range].foregroundColor = .accentColor
        }
        return Text(text).font(font)
    }
}
