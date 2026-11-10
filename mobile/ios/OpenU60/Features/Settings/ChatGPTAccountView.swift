import AuthenticationServices
import SwiftUI

struct ChatGPTAccountView: View {
    @State private var account = ChatGPTAccount.shared
    @State private var busy = false
    @State private var error: String?

    var body: some View {
        List {
            if let identity = account.identity {
                Section {
                    LabeledContent("Account", value: identity.email ?? identity.accountID)
                    if let plan = identity.plan { LabeledContent("Plan", value: plan.capitalized) }
                }
                Section {
                    Button("Sign out", role: .destructive) { account.signOut() }
                }
            } else {
                Section {
                    ChatGPTSignInButton(busy: $busy, error: $error)
                } footer: {
                    Text("Call recordings are sent to OpenAI for transcription and insights.")
                }
            }
            if let error { Text(error).font(.footnote).foregroundStyle(.red) }
        }
        .navigationTitle("ChatGPT")
        .navigationBarTitleDisplayMode(.inline)
    }
}

/// Signs in with ChatGPT and then runs `then`; cancelling the sheet is not an error.
struct ChatGPTSignInButton: View {
    var title: LocalizedStringKey = "Sign in with ChatGPT"
    @Binding var busy: Bool
    @Binding var error: String?
    var then: () -> Void = {}
    @Environment(\.webAuthenticationSession) private var session

    var body: some View {
        Button {
            busy = true; error = nil
            Task {
                defer { busy = false }
                do { try await ChatGPTAccount.shared.signIn(using: session); then() }
                catch let failure as ASWebAuthenticationSessionError where failure.code == .canceledLogin {}
                catch { self.error = error.localizedDescription }
            }
        } label: {
            HStack {
                Label(title, systemImage: "sparkles")
                Spacer()
                if busy { ProgressView() }
            }
        }
        .disabled(busy)
    }
}
