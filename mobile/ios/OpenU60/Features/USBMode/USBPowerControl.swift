import SwiftUI

/// The phone-charging switch. Off until the router confirms output is on. Each change is
/// confirmed first: the switch sits where a stray tap lands, and either direction drains the
/// router battery or leaves the phone uncharged.
struct USBChargeToggle: View {
    let viewModel: USBConnectionViewModel
    @State private var pending: Bool?

    var body: some View {
        Toggle("Charge phone", isOn: Binding(
            get: { viewModel.usbStatus.powerbankActive },
            set: { pending = $0 }))
            .disabled(viewModel.isLoading)
            .accessibilityIdentifier("usb-charge-phone")
            .confirmationDialog(pending == true ? "Charge the phone from the router battery?" : "Stop charging the phone?",
                                isPresented: Binding(get: { pending != nil }, set: { if !$0 { pending = nil } }),
                                titleVisibility: .visible, presenting: pending) { enable in
                Button(enable ? "Start charging" : "Stop charging") {
                    Task { if enable { await viewModel.enablePowerbank() } else { await viewModel.disablePowerbank() } }
                }
            }
    }
}

/// The switch in the corner of the Home battery tile, with a warning when the last change failed.
struct BatteryTileChargeSwitch: View {
    let viewModel: USBConnectionViewModel

    var body: some View {
        HStack(spacing: 6) {
            if viewModel.isLoading {
                ProgressView().controlSize(.mini)
            } else if viewModel.messageIsError, let message = viewModel.message {
                Image(systemName: "exclamationmark.triangle.fill")
                    .font(.footnote)
                    .foregroundStyle(.red)
                    .accessibilityLabel(message)
            }
            USBChargeToggle(viewModel: viewModel)
                .labelsHidden()
                .tint(.green)
        }
    }
}

/// Phone charging in the battery sheet: the switch, why output last stopped, and the reserve.
struct USBChargeSection: View {
    let viewModel: USBConnectionViewModel

    var body: some View {
        Section {
            USBChargeToggle(viewModel: viewModel)
            NavigationLink("Power reserve") { USBPowerReserveSettings(viewModel: viewModel) }
        } footer: {
            if viewModel.messageIsError, let message = viewModel.message {
                Text(message).foregroundStyle(.red)
            } else if let stop = viewModel.powerReserve?.stopText {
                Text(stop)
            }
        }
    }
}

struct USBPowerReserveSettings: View {
    @Bindable var viewModel: USBConnectionViewModel
    @Environment(\.dismiss) private var dismiss
    @State private var loaded = false
    @State private var keepBattery = false
    @State private var batteryPercent = 20
    @State private var keepRuntime = false
    @State private var runtimeMinutes = 120

    private var policy: USBPowerReservePolicy {
        .init(minCapacityPercent: keepBattery ? batteryPercent : nil,
              reserveMinutes: keepRuntime ? runtimeMinutes : nil)
    }

    var body: some View {
        Form {
            if let error = viewModel.reserveError {
                Section { Text(error).foregroundStyle(.red) }
            }
            if loaded {
                Section {
                    Toggle("Keep battery reserve", isOn: $keepBattery)
                    if keepBattery {
                        Stepper(value: $batteryPercent, in: 1...100) {
                            LabeledContent("Minimum battery", value: "\(batteryPercent)%")
                        }
                        .accessibilityIdentifier("usb-reserve-battery")
                    }
                    Toggle("Reserve router runtime", isOn: $keepRuntime)
                    if keepRuntime {
                        Stepper(value: $runtimeMinutes, in: 15...2880, step: 15) {
                            LabeledContent("Keep for router", value: duration(runtimeMinutes))
                        }
                        .accessibilityIdentifier("usb-reserve-runtime")
                    }
                } footer: {
                    Text("Output stops at either reserve, even with the app closed, and stays off until you turn it on.")
                }
                if keepRuntime {
                    Section {
                        LabeledContent("Remaining runtime", value: viewModel.powerReserve?.runtimeText ?? "—")
                        if let load = viewModel.powerReserve?.routerLoadW {
                            LabeledContent("Measured router load", value: String(format: "%.1f W", load))
                        }
                        if viewModel.powerReserve?.baselineReady != true {
                            Text("Leave USB output off for 10 seconds after saving to measure the router’s load.")
                                .font(.footnote).foregroundStyle(.secondary)
                        }
                    } header: { Text("Router-only estimate") } footer: {
                        Text("Output can’t run without a reliable estimate.")
                    }
                }
                if let stop = viewModel.powerReserve?.stopText {
                    Section { Text(stop).foregroundStyle(.secondary) }
                }
            } else if viewModel.reserveError == nil {
                Section { ProgressView("Loading power reserve…") }
            } else {
                Section {
                    Button("Retry") { Task { await load() } }
                    if viewModel.powerReserve != nil {
                        Button("Replace unreadable settings") { loaded = true }
                    }
                }
            }
        }
        .navigationTitle("Power reserve")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                Button("Save") {
                    Task {
                        if await viewModel.savePowerReserve(policy) {
                            await viewModel.refresh()
                            dismiss()
                        }
                    }
                }
                .disabled(!loaded || viewModel.isLoading)
            }
        }
        .task { await load() }
    }

    private func load() async {
        await viewModel.loadPowerReserve()
        guard let stored = viewModel.powerReserve?.policy else { return }
        keepBattery = stored.minCapacityPercent != nil
        batteryPercent = stored.minCapacityPercent ?? 20
        keepRuntime = stored.reserveMinutes != nil
        runtimeMinutes = stored.reserveMinutes ?? 120
        loaded = true
    }

    private func duration(_ minutes: Int) -> String {
        minutes >= 60 ? "\(minutes / 60)h \(minutes % 60)m" : "\(minutes)m"
    }
}
