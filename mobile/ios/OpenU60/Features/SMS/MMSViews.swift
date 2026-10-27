import SwiftUI
import UIKit

/// An incoming MMS in a conversation: what the notification said until the user downloads it,
/// then its pictures, text and attachments.
struct MMSCard: View {
    let mms: MMSInfo
    let viewModel: SMSViewModel
    @State private var confirmingRoaming = false
    @State private var starting = false
    @State private var failure: String?

    private var sizeText: String? {
        mms.size.map { ByteCountFormatter.string(fromByteCount: Int64($0), countStyle: .file) }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if mms.status == .downloaded, let id = mms.id {
                ForEach(mms.parts ?? []) { part in
                    MMSPartView(mmsID: id, part: part, viewModel: viewModel)
                }
            } else {
                Label(mms.subject?.isEmpty == false ? mms.subject! : "MMS", systemImage: "photo.on.rectangle.angled")
                    .font(.body.weight(.semibold))
                status
            }
        }
        .padding(12)
        .background(Color(.systemGray5), in: RoundedRectangle(cornerRadius: 18))
        .alert("Download while roaming?", isPresented: $confirmingRoaming) {
            Button("Download") { start(roamingConfirmed: true) }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("You're roaming. Downloading this MMS\(sizeText.map { " (\($0))" } ?? "") uses roaming mobile data, which may be charged.")
        }
    }

    @ViewBuilder private var status: some View {
        switch mms.status {
        case .unavailable:
            Text("Arrived before MMS support was installed and can't be downloaded.")
                .font(.footnote).foregroundStyle(.secondary)
        case .downloading:
            HStack(spacing: 8) {
                ProgressView()
                Text("Downloading…").font(.footnote).foregroundStyle(.secondary)
            }
        case .notified, .failed, .downloaded:
            if mms.isExpired {
                Text("Expired on the carrier's server").font(.footnote).foregroundStyle(.secondary)
            } else {
                if let message = failure ?? mms.error.map(Self.describe) {
                    Label(message, systemImage: "exclamationmark.circle.fill")
                        .font(.footnote).foregroundStyle(.red)
                }
                Button {
                    start(roamingConfirmed: false)
                } label: {
                    Text(mms.status == .failed ? "Try Again" : "Download\(sizeText.map { " · \($0)" } ?? "")")
                        .font(.footnote.weight(.semibold))
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
                .disabled(starting)
            }
        }
    }

    private func start(roamingConfirmed: Bool) {
        guard let id = mms.id else { return }
        starting = true
        failure = nil
        Task {
            defer { starting = false }
            do {
                if try await viewModel.downloadMMS(id, roamingConfirmed: roamingConfirmed) == .needsRoamingConfirmation {
                    confirmingRoaming = true
                }
            } catch AgentError.serverError(let code) {
                failure = Self.describe(code)
            } catch {
                if !error.isCancellation { failure = error.localizedDescription }
            }
        }
    }

    static func describe(_ code: String) -> String {
        switch code {
        case "mms_expired": "Expired on the carrier's server"
        case "mms_carrier_unsupported": "MMS settings for this SIM's carrier aren't known"
        case "no_cellular_service": "No cellular service"
        case "mms_download_busy": "Another MMS is downloading"
        case "interrupted": "The download was interrupted"
        default: "Download failed (\(code))"
        }
    }
}

private struct MMSPartView: View {
    let mmsID: UUID
    let part: MMSPart
    let viewModel: SMSViewModel
    @State private var image: UIImage?
    @State private var file: URL?
    @State private var failed = false

    var body: some View {
        Group {
            if part.contentType.hasPrefix("image/") {
                if let image {
                    Image(uiImage: image)
                        .resizable()
                        .scaledToFit()
                        .frame(maxWidth: 240)
                        .clipShape(RoundedRectangle(cornerRadius: 12))
                        .accessibilityLabel(part.name ?? "Picture")
                } else if failed {
                    Label("Picture couldn't be loaded", systemImage: "photo").font(.footnote).foregroundStyle(.secondary)
                } else {
                    ProgressView().frame(width: 120, height: 90)
                }
            } else if let text = part.text {
                Text(text).textSelection(.enabled)
            } else if part.contentType != "application/smil" {
                if let file {
                    ShareLink(item: file) {
                        Label(part.name ?? part.contentType, systemImage: "paperclip").font(.footnote)
                    }
                } else {
                    Label(part.name ?? part.contentType, systemImage: "paperclip")
                        .font(.footnote).foregroundStyle(.secondary)
                }
            }
        }
        .task(id: part.index) { await load() }
    }

    private func load() async {
        // The SMIL part only lays the others out.
        guard part.text == nil, part.contentType != "application/smil" else { return }
        do {
            let data = try await viewModel.mmsPart(mmsID, index: part.index)
            if part.contentType.hasPrefix("image/") {
                image = UIImage(data: data)
                failed = image == nil
            } else {
                let name = (part.name?.isEmpty == false ? part.name! : "attachment-\(part.index)")
                    .replacingOccurrences(of: "/", with: "_")
                let url = URL.temporaryDirectory.appending(path: "\(mmsID.uuidString)-\(name)")
                try data.write(to: url, options: .atomic)
                file = url
            }
        } catch {
            failed = !error.isCancellation
        }
    }
}
