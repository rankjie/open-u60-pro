import SwiftUI

/// Charge limit controls, shared by Power & system and Home's battery sheet.
struct ChargeLimitSection: View {
    @Bindable var viewModel: DeviceControlViewModel

    var body: some View {
        Section {
            Toggle("Charge Limit", isOn: Binding(
                get: { viewModel.chargeLimitEnabled },
                set: { val in
                    viewModel.chargeLimitEnabled = val
                    Task { await viewModel.setChargeLimit(enabled: val, limit: viewModel.chargeLimit) }
                }
            ))
                .disabled(viewModel.isLoading)

            if viewModel.chargeLimitEnabled {
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 0) {
                        Text("Stop at ")
                            .font(.subheadline)
                        AnimatedNumber(value: viewModel.chargeLimit, font: .subheadline.monospacedDigit(), textColor: .primary, suffix: "%")
                    }
                    Slider(
                        value: Binding(
                            get: { Double(viewModel.chargeLimit) },
                            set: { viewModel.chargeLimit = Int($0) }
                        ),
                        in: 50...100,
                        step: 5
                    ) {
                        Text("Charge Limit")
                    } onEditingChanged: { editing in
                        if !editing {
                            Task { await viewModel.setChargeLimit(enabled: true, limit: viewModel.chargeLimit) }
                        }
                    }
                    .disabled(viewModel.isLoading)
                }

                Stepper(value: Binding(
                    get: { viewModel.hysteresis },
                    set: { newVal in
                        viewModel.hysteresis = newVal
                        Task { await viewModel.setChargeLimit(enabled: true, limit: viewModel.chargeLimit, hysteresis: newVal) }
                    }
                ), in: 1...20) {
                    HStack(spacing: 0) {
                        Text("Resume gap: ")
                            .font(.body)
                        AnimatedNumber(value: viewModel.hysteresis, font: .body.monospacedDigit(), textColor: .primary, suffix: "%")
                    }
                }
                .disabled(viewModel.isLoading)
            }
        } footer: {
            if viewModel.chargeLimitEnabled {
                Text("Charging stops at \(viewModel.chargeLimit)% and resumes at \(viewModel.chargeLimit - viewModel.hysteresis)%.\n\nThe resume gap prevents the charger from rapidly switching on and off. A smaller gap (e.g. 2%) keeps the battery closer to your target but toggles the charger more often. A larger gap (e.g. 10%) means fewer charge cycles but the battery level will swing more.\n\nDefault: 5% — good balance for most users.")
            } else {
                Text("Stops charging when battery reaches the set level. Extends battery lifespan.")
            }
        }
    }
}

/// Reboot behind a password check, so any screen can offer it without its own sheet state.
struct RestartRouterButton: View {
    let viewModel: DeviceControlViewModel
    @State private var confirming = false

    var body: some View {
        Button("Reboot Router", systemImage: "arrow.clockwise") { confirming = true }
            .disabled(viewModel.isLoading)
            .sheet(isPresented: $confirming) {
                PasswordConfirmView(
                    title: "Reboot Router",
                    message: "Enter your router password to confirm reboot.",
                    confirmLabel: "Reboot"
                ) {
                    await viewModel.reboot()
                }
            }
    }
}
