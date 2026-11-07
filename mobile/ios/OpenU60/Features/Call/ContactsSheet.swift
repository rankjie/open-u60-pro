import SwiftUI

/// Contacts to call, A–Z with Chinese names under their pinyin initial, as the Phone app
/// lists them. A contact with one number is picked by a tap; one with several asks which.
struct ContactsSheet: View {
    let pick: (ContactDirectory.Entry) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var query = ""
    @State private var choosing: [ContactDirectory.Entry] = []

    private struct Person: Identifiable {
        let id: String
        let name: String
        let numbers: [ContactDirectory.Entry]
        let sortKey: String
        var initial: String {
            guard let first = sortKey.first, first.isASCII, first.isLetter else { return "#" }
            return String(first).uppercased()
        }
    }

    private var sections: [(initial: String, people: [Person])] {
        let directory = ContactDirectory.shared
        let entries = query.isEmpty ? directory.entries : directory.suggestions(for: query, limit: .max)
        let people = Dictionary(grouping: entries, by: \.contactID).map { id, numbers in
            let name = numbers[0].name
            let latin = name.applyingTransform(.toLatin, reverse: false)?
                .applyingTransform(.stripDiacritics, reverse: false) ?? name
            return Person(id: id, name: name, numbers: numbers, sortKey: latin)
        }
        .sorted { $0.sortKey.localizedStandardCompare($1.sortKey) == .orderedAscending }
        let grouped = Dictionary(grouping: people, by: \.initial)
        return grouped.keys.sorted { a, b in a == "#" ? false : (b == "#" ? true : a < b) }
            .map { ($0, grouped[$0]!) }
    }

    var body: some View {
        NavigationStack {
            List {
                ForEach(sections, id: \.initial) { section in
                    Section(section.initial) {
                        ForEach(section.people) { person in
                            Button {
                                if person.numbers.count == 1 { choose(person.numbers[0]) } else { choosing = person.numbers }
                            } label: {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(person.name).foregroundStyle(.primary)
                                    if person.numbers.count == 1 {
                                        Text(person.numbers[0].number).font(.subheadline).foregroundStyle(.secondary)
                                    }
                                }
                            }
                        }
                    }
                }
            }
            .listStyle(.plain)
            .overlay {
                if ContactDirectory.shared.accessDenied {
                    ContentUnavailableView {
                        Label("No Access to Contacts", systemImage: "person.crop.circle.badge.xmark")
                    } actions: {
                        Button("Open Settings") {
                            if let url = URL(string: UIApplication.openSettingsURLString) { UIApplication.shared.open(url) }
                        }
                    }
                } else if sections.isEmpty {
                    if query.isEmpty {
                        ContentUnavailableView("No Contacts", systemImage: "person.crop.circle")
                    } else {
                        ContentUnavailableView.search(text: query)
                    }
                }
            }
            .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always), prompt: "Name or number")
            .navigationTitle("Contacts")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
            }
            .confirmationDialog(choosing.first?.name ?? "", isPresented: Binding(get: { !choosing.isEmpty }, set: { if !$0 { choosing = [] } }),
                                titleVisibility: .visible) {
                ForEach(choosing) { entry in
                    Button([entry.label, entry.number].compactMap { $0 }.joined(separator: "  ")) { choose(entry) }
                }
            }
        }
    }

    private func choose(_ entry: ContactDirectory.Entry) {
        choosing = []
        dismiss()
        pick(entry)
    }
}
