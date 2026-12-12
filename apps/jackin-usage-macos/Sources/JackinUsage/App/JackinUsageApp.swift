// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit

@MainActor
public final class AppDelegate: NSObject, NSApplicationDelegate {
    private let processStartedAt = ProcessInfo.processInfo.systemUptime
    private var container: AppContainer?
    private var statusItemController: StatusItemController?
    private var singleInstanceLock: SingleInstanceLock.Token?
    private let makeSource: @MainActor () -> any UsageSource

    private let makeScripts: @MainActor () -> any TerminalScriptProviding
    private let makeDetails: @MainActor () -> any AccountDetailsProviding
    private let makeConnection: @MainActor () -> any JackinConnectionProviding

    init(
        makeSource: @escaping @MainActor () -> any UsageSource,
        makeScripts: @escaping @MainActor () -> any TerminalScriptProviding = { NoTerminalScripts() },
        makeDetails: @escaping @MainActor () -> any AccountDetailsProviding = { NoAccountDetails() },
        makeConnection: @escaping @MainActor () -> any JackinConnectionProviding = { NoJackinConnection() }
    ) {
        self.makeSource = makeSource
        self.makeScripts = makeScripts
        self.makeDetails = makeDetails
        self.makeConnection = makeConnection
        super.init()
    }

    public override convenience init() {
        let live = ProcessUsageSource()
        self.init(
            makeSource: { live },
            makeScripts: { ProcessTerminalScripts(locator: live.locator) },
            makeDetails: { live },
            makeConnection: { live }
        )
    }

    func makeContainer(defaults: UserDefaults = .standard, pasteboard: NSPasteboard = .general) -> AppContainer {
        AppContainer(
            source: makeSource(),
            scripts: makeScripts(),
            detailsSource: makeDetails(),
            connection: makeConnection(),
            defaults: defaults,
            pasteboard: pasteboard
        )
    }

    public func applicationDidFinishLaunching(_ notification: Notification) {
        AppLog.bootstrap()
        URLCache.shared = URLCache(memoryCapacity: 0, diskCapacity: 0)
        if let bundleID = Bundle.main.bundleIdentifier {
            switch SingleInstanceLock.acquire(bundleIdentifier: bundleID) {
            case .acquired(let token):
                singleInstanceLock = token
            case .alreadyRunning:
                let myPID = NSRunningApplication.current.processIdentifier
                NSRunningApplication.runningApplications(withBundleIdentifier: bundleID)
                    .first { $0.processIdentifier != myPID && !$0.isTerminated && kill($0.processIdentifier, 0) == 0 }?
                    .activate()
                NSApp.terminate(nil)
                return
            case .failed(let message):
                AppLog.error(.lifecycle, "single-instance lock unavailable: \(message)")
            }
        }
        NSApp.disableRelaunchOnLogin()
        AppearanceSetting.applyCurrent()
        let container = makeContainer()
        self.container = container
        container.terminalRunner.sweep()
        container.startRefreshing()
        statusItemController = StatusItemController(container: container)
        let launchDurationMS = Int((ProcessInfo.processInfo.systemUptime - processStartedAt) * 1_000)
        AppLog.info(.lifecycle, "launch to status item ready: \(launchDurationMS) ms")
    }

    public func applicationShouldHandleReopen(_ _: NSApplication, hasVisibleWindows _: Bool) -> Bool {
        statusItemController?.presentPanel()
        return true
    }
}
