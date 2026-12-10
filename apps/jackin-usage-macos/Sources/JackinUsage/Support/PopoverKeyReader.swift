// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI
import AppKit

enum PopoverKey {
    case escape
    case `return`
    case settings
    case undo
}

extension PopoverKey {
    init?(_ event: NSEvent) {
        let modifiers = event.modifierFlags.intersection([.command, .option, .control, .shift])
        switch (event.keyCode, modifiers, event.characters?.lowercased()) {
        case (53, _, _): self = .escape
        case (36, [], _): self = .return
        case (_, [.command], ","): self = .settings
        case (_, [.command], "z"): self = .undo
        default: return nil
        }
    }
}

struct PopoverKeyReader: NSViewRepresentable {
    var onKey: @MainActor (PopoverKey) -> Bool

    func makeNSView(context: Context) -> NSView {
        let view = MonitorView()
        view.reader = self
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        (nsView as? MonitorView)?.reader = self
    }

    final class MonitorView: NSView {
        var reader: PopoverKeyReader?
        private var monitor: Any?

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if let monitor {
                NSEvent.removeMonitor(monitor)
                self.monitor = nil
            }
            guard window != nil else { return }
            monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
                guard let key = PopoverKey(event) else { return event }
                let eventWindow = event.window
                let consumed = MainActor.assumeIsolated { () -> Bool in
                    guard let self, let reader = self.reader, let window = self.window, window.isVisible else { return false }
                    guard eventWindow === window else { return false }
                    if window.firstResponder is NSText {
                        return false
                    }
                    if reader.onKey(key) { return true }
                    guard key == .escape else { return false }
                    (window as? MenuBarPanel)?.onDismiss?()
                    return true
                }
                return consumed ? nil : event
            }
        }
    }
}
