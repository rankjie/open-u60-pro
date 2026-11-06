import SwiftUI

/// Battery and power behaviour: what Home's battery sheet opens and Power & system lists first.
struct PowerSettingsView: View {
    @Bindable var viewModel: DeviceControlViewModel

    var body: some View {
        List {
            ChargeLimitSection(viewModel: viewModel)

            Section {
                Toggle("Power-save Mode", isOn: Binding(
                    get: { viewModel.powerSaveEnabled },
                    set: { val in
                        viewModel.powerSaveEnabled = val
                        Task { await viewModel.setPowerSave(enabled: val) }
                    }
                ))
                    .disabled(viewModel.isLoading)
            } footer: {
                Text("Restricts data communication speed to reduce consumption and extend battery life.")
            }

            Section {
                Toggle("Fast Boot", isOn: Binding(
                    get: { viewModel.fastBootEnabled },
                    set: { val in
                        viewModel.fastBootEnabled = val
                        Task { await viewModel.setFastBoot(enabled: val) }
                    }
                ))
                    .disabled(viewModel.isLoading)
            } footer: {
                Text("When enabled, powering off suspends to RAM for near-instant boot. Disabling uses full shutdown (saves battery when off).")
            }

            Section {
                Toggle("Auto Sleep", isOn: Binding(
                    get: { viewModel.autoSleepEnabled },
                    set: { val in
                        viewModel.autoSleepEnabled = val
                        Task { await viewModel.setAutoSleep(enabled: val, timeout: val ? viewModel.autoSleepTimeout : nil) }
                    }
                ))
                    .disabled(viewModel.isLoading)

                if viewModel.autoSleepEnabled {
                    Picker("Idle Timeout", selection: Binding(
                        get: { viewModel.autoSleepTimeout },
                        set: { newVal in
                            viewModel.autoSleepTimeout = newVal
                            Task { await viewModel.setAutoSleep(enabled: true, timeout: newVal) }
                        }
                    )) {
                        Text("5 min").tag("5")
                        Text("10 min").tag("10")
                        Text("20 min").tag("20")
                        Text("30 min").tag("30")
                        Text("1 hour").tag("60")
                        Text("2 hours").tag("120")
                    }
                    .disabled(viewModel.isLoading)
                }
            } footer: {
                Text("Automatically enters low-power sleep when no WiFi clients are connected and the idle timeout expires. Press the power button to wake.")
            }

        }
        .task { await viewModel.refresh() }
        .navigationTitle("Battery & power")
        .operationStatus(message: viewModel.message, isError: viewModel.messageIsError, isLoading: viewModel.isLoading)
    }
}

/// Reboot and factory reset, kept apart from everyday power settings.
struct RestartResetView: View {
    @Bindable var viewModel: DeviceControlViewModel

    var body: some View {
        List {
            Section {
                RestartRouterButton(viewModel: viewModel)
            } footer: {
                Text("The router will restart. This takes about 60 seconds.")
            }

            Section {
                Button("Factory Reset", role: .destructive) {
                    viewModel.showFactoryResetConfirm = true
                }
                .disabled(viewModel.isLoading)
            } footer: {
                Text("This will erase all settings and restore factory defaults. This cannot be undone.")
            }
        }
        .task { await viewModel.refresh() }
        .navigationTitle("Restart & reset")
        .operationStatus(message: viewModel.message, isError: viewModel.messageIsError, isLoading: viewModel.isLoading)
        .sheet(isPresented: $viewModel.showFactoryResetConfirm) {
            PasswordConfirmView(
                title: "Factory Reset",
                message: "This will erase ALL settings. Enter your router password to confirm.",
                confirmLabel: "Factory Reset"
            ) {
                await viewModel.factoryReset()
            }
        }
    }
}
