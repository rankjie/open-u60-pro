import SwiftUI

struct SMSComposeView: View {
    var viewModel: SMSViewModel
    var onSent: (String) -> Void = { _ in }
    @Environment(\.dismiss) private var dismiss
    @State private var number = ""
    @State private var messageText = ""
    @FocusState private var numberFocused: Bool
    @FocusState private var messageFocused: Bool

    private var charInfo: String {
        let encType = SMSParser.getEncodeType(messageText)
        let maxPerSegment = encType == "UNICODE" ? 67 : 153
        let maxTotal = encType == "UNICODE" ? 335 : 765
        let segments = messageText.isEmpty ? 0 : (messageText.count + maxPerSegment - 1) / maxPerSegment
        return "\(messageText.count)/\(maxTotal) (\(segments) SMS)"
    }

    /// A typed name has to be picked from the suggestions before it can be sent to.
    private var isNumber: Bool {
        number.contains(where: \.isNumber) && number.allSatisfy { $0.isNumber || "+-() ".contains($0) }
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                HStack(spacing: 12) {
                    Text("To:")
                        .foregroundStyle(.secondary)
                    TextField("Name or number", text: $number)
                        .keyboardType(.namePhonePad)
                        .textContentType(.telephoneNumber)
                        .autocorrectionDisabled()
                        .focused($numberFocused)
                        .accessibilityLabel("Recipient")
                        .accessibilityIdentifier("sms-recipient")
                    if let name = ContactDirectory.shared.name(for: number) {
                        Text(name).foregroundStyle(.secondary).lineLimit(1)
                    }
                }
                .padding(.horizontal, 20)
                .padding(.vertical, 16)
                .disabled(viewModel.isSending)
                Divider().padding(.leading, 20)
                RecipientSuggestions(text: number) { entry in
                    number = String(entry.number.filter { $0.isNumber || $0 == "+" })
                    messageFocused = true
                }
                Spacer(minLength: 0)
            }
            .background(Color(.systemBackground))
            .safeAreaInset(edge: .bottom, spacing: 0) {
                VStack(spacing: 4) {
                    if let error = viewModel.error {
                        Text(error)
                            .font(.footnote)
                            .foregroundStyle(.red)
                            .padding(.horizontal, 20)
                    }
                    if !messageText.isEmpty {
                        Text(charInfo)
                            .font(.caption2.monospacedDigit())
                            .foregroundStyle(.secondary)
                            .frame(maxWidth: .infinity, alignment: .trailing)
                            .padding(.horizontal, 24)
                    }
                    SMSInputBar(text: $messageText, isFocused: $messageFocused, isSending: viewModel.isSending,
                                canSend: isNumber) {
                        let recipient = number
                        let message = messageText
                        Task {
                            if await viewModel.sendSMS(to: recipient, message: message) {
                                onSent(recipient)
                                dismiss()
                            }
                        }
                    }
                    .disabled(viewModel.isSending)
                }
                .padding(.top, 4)
                .legacyBarBackground()
            }
            .navigationTitle("New Message")
            .scrollDismissesKeyboard(.interactively)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    if numberFocused || messageFocused {
                        Button("Hide keyboard", systemImage: "keyboard.chevron.compact.down") {
                            numberFocused = false
                            messageFocused = false
                        }
                        .labelStyle(.iconOnly)
                        .accessibilityIdentifier("dismiss-keyboard")
                    }
                }
            }
            .onAppear { numberFocused = true }
        }
    }
}

struct SMSInputBar: View {
    @Binding var text: String
    @FocusState.Binding var isFocused: Bool
    let isSending: Bool
    var canSend = true
    let onSend: () -> Void

    private var sendEnabled: Bool {
        canSend && !isSending && !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        HStack(alignment: .bottom, spacing: 4) {
            TextField("Text Message", text: $text, axis: .vertical)
                .textFieldStyle(.plain)
                .lineLimit(1...5)
                .focused($isFocused)
                .padding(.leading, 14)
                .padding(.vertical, 11)
                .accessibilityLabel("Message")
                .accessibilityIdentifier("sms-message-input")
            Group {
                if isSending {
                    ProgressView()
                        .accessibilityLabel("Sending message")
                } else {
                    Button(action: onSend) {
                        Image(systemName: "arrow.up.circle.fill")
                            .font(.system(size: 30, weight: .semibold))
                            .foregroundStyle(sendEnabled ? Color.green : Color(.systemGray3))
                            .frame(width: 44, height: 44)
                    }
                    .buttonStyle(.plain)
                    .disabled(!sendEnabled)
                    .accessibilityLabel("Send message")
                    .accessibilityIdentifier("sms-send")
                }
            }
            .frame(width: 44, height: 44)
        }
        .glassSurface(RoundedRectangle(cornerRadius: 24, style: .continuous), interactive: true)
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
    }
}

/// Contacts matching the recipient being typed, by name or number, as Messages lists them.
private struct RecipientSuggestions: View {
    let text: String
    let pick: (ContactDirectory.Entry) -> Void

    var body: some View {
        let contacts = ContactDirectory.shared
        // A number that already belongs to a contact needs no list.
        if contacts.name(for: text) == nil {
            let matches = contacts.suggestions(for: text, limit: 20)
            if !matches.isEmpty {
                List(matches) { entry in
                    Button { pick(entry) } label: {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(entry.name).foregroundStyle(.primary)
                            Text([entry.label, entry.number].compactMap { $0 }.joined(separator: "  "))
                                .font(.subheadline).foregroundStyle(.secondary)
                        }
                    }
                    .accessibilityIdentifier("sms-recipient-suggestion")
                }
                .listStyle(.plain)
            }
        }
    }
}
