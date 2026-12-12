// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Darwin
import Foundation
import os

struct JackinProcessResult: Sendable {
    let status: Int32
    let stdout: Data
    let stderr: Data
}

enum JackinProcessError: Error, LocalizedError, Sendable {
    case launchFailed(String)
    case timedOut
    case outputLimitExceeded
    case nonZeroExit(status: Int32, stderr: String)

    var errorDescription: String? {
        switch self {
        case .launchFailed(let message):
            return message
        case .timedOut:
            return String(localized: "The jackin command timed out.")
        case .outputLimitExceeded:
            return String(localized: "The jackin output exceeded the size limit.")
        case .nonZeroExit(let status, let stderr):
            let detail = stderr.trimmingCharacters(in: .whitespacesAndNewlines)
            return detail.isEmpty
                ? String(localized: "jackin exited with code \(status).")
                : detail
        }
    }
}

struct JackinProcessRunner: Sendable {
    typealias Executor = @Sendable (
        _ executable: String,
        _ arguments: [String],
        _ environment: [String: String],
        _ timeout: Duration
    ) async throws -> JackinProcessResult

    static let defaultMaxOutputBytes = 8 * 1024 * 1024
    static let defaultMaxStderrBytes = 1024 * 1024

    let maxOutputBytes: Int
    let maxStderrBytes: Int
    private let executor: Executor?

    init(
        maxOutputBytes: Int = defaultMaxOutputBytes,
        maxStderrBytes: Int = defaultMaxStderrBytes,
        executor: Executor? = nil
    ) {
        self.maxOutputBytes = maxOutputBytes
        self.maxStderrBytes = maxStderrBytes
        self.executor = executor
    }

    func run(
        executable: String,
        arguments: [String],
        environment: [String: String],
        timeout: Duration
    ) async throws -> JackinProcessResult {
        try Task.checkCancellation()
        if let executor {
            return try await executor(executable, arguments, environment, timeout)
        }

        let process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = arguments
        process.environment = environment

        let stdoutPipe = Pipe()
        let stderrPipe = Pipe()
        process.standardOutput = stdoutPipe
        process.standardError = stderrPipe
        process.standardInput = FileHandle.nullDevice

        let state = CollectorState()
        let maxOut = maxOutputBytes
        let maxErr = maxStderrBytes
        let ioGroup = DispatchGroup()

        let readOutHandle = stdoutPipe.fileHandleForReading
        let readErrHandle = stderrPipe.fileHandleForReading

        process.terminationHandler = { terminated in
            DispatchQueue.global(qos: .userInitiated).async {
                _ = ioGroup.wait(timeout: .now() + .milliseconds(250))
                state.finish(status: terminated.terminationStatus)
            }
        }

        ioGroup.enter()
        ioGroup.enter()

        do {
            try process.run()
        } catch {
            process.terminationHandler = nil
            ioGroup.leave()
            ioGroup.leave()
            throw JackinProcessError.launchFailed(error.localizedDescription)
        }

        Self.startPipeReader(handle: readOutHandle, group: ioGroup) { chunk in
            state.appendStdout(chunk, cap: maxOut) {
                Self.terminateAndEscalate(process)
            }
        }
        Self.startPipeReader(handle: readErrHandle, group: ioGroup) { chunk in
            state.appendStderr(chunk, cap: maxErr)
        }

        let timeoutTask = Task {
            try await Task.sleep(for: timeout)
            guard !Task.isCancelled else { return }
            state.fail(JackinProcessError.timedOut)
            Self.terminateAndEscalate(process)
        }

        let outcome = await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                state.wait(continuation)
            }
        } onCancel: {
            state.fail(CancellationError())
            Self.terminateAndEscalate(process)
        }
        timeoutTask.cancel()
        return try outcome.get()
    }

    private static func startPipeReader(
        handle: FileHandle,
        group: DispatchGroup,
        onChunk: @escaping @Sendable (Data) -> Bool
    ) {
        let fd = handle.fileDescriptor
        DispatchQueue.global(qos: .userInitiated).async {
            withExtendedLifetime(handle) {
                drainPipe(fd: fd, onChunk: onChunk)
            }
            group.leave()
        }
    }

    private static func drainPipe(fd: Int32, onChunk: (Data) -> Bool) {
        var buffer = [UInt8](repeating: 0, count: 65_536)
        while true {
            let count = Darwin.read(fd, &buffer, buffer.count)
            if count > 0 {
                let keepReading = onChunk(Data(buffer[0..<count]))
                if !keepReading { break }
            } else if count == 0 {
                break
            } else if errno != EINTR {
                break
            }
        }
    }

    private static func terminateAndEscalate(_ process: Process) {
        guard process.isRunning else { return }
        let pid = process.processIdentifier
        process.terminate()
        guard pid > 0 else { return }
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + .milliseconds(250)) {
            if process.isRunning {
                Darwin.kill(pid, SIGKILL)
            }
        }
    }
}

private final class CollectorState: @unchecked Sendable {
    private let lock = OSAllocatedUnfairLock()
    private var stdout = Data()
    private var stderr = Data()
    private var overflowed = false
    private var finished = false
    private var failure: Error?
    private var exitStatus: Int32 = 0
    private var continuation: CheckedContinuation<Result<JackinProcessResult, Error>, Never>?

    func appendStdout(_ chunk: Data, cap: Int, onOverflow: () -> Void) -> Bool {
        let result: (exceeded: Bool, keepReading: Bool) = lock.withLock {
            guard !overflowed, !finished else { return (false, false) }
            if stdout.count + chunk.count > cap {
                overflowed = true
                return (true, false)
            }
            stdout.append(chunk)
            return (false, true)
        }
        if result.exceeded { onOverflow() }
        return result.keepReading
    }

    func appendStderr(_ chunk: Data, cap: Int) -> Bool {
        lock.withLock {
            guard !finished else { return false }
            let remaining = cap - stderr.count
            if remaining > 0 {
                stderr.append(chunk.prefix(remaining))
            }
            return true
        }
    }

    func wait(_ continuation: CheckedContinuation<Result<JackinProcessResult, Error>, Never>) {
        let immediate: Result<JackinProcessResult, Error>? = lock.withLock {
            if finished {
                return terminalResultLocked()
            }
            self.continuation = continuation
            return nil
        }
        if let immediate { continuation.resume(returning: immediate) }
    }

    func finish(status: Int32) {
        let pair: (CheckedContinuation<Result<JackinProcessResult, Error>, Never>?, Result<JackinProcessResult, Error>)? = lock.withLock {
            guard !finished else { return nil }
            finished = true
            exitStatus = status
            let target = self.continuation
            self.continuation = nil
            return (target, terminalResultLocked())
        }
        pair?.0?.resume(returning: pair!.1)
    }

    func fail(_ error: Error) {
        let continuation: CheckedContinuation<Result<JackinProcessResult, Error>, Never>? = lock.withLock {
            guard !finished else { return nil }
            finished = true
            failure = error
            let target = self.continuation
            self.continuation = nil
            return target
        }
        continuation?.resume(returning: .failure(error))
    }

    private func terminalResultLocked() -> Result<JackinProcessResult, Error> {
        if let failure {
            return .failure(failure)
        }
        if overflowed {
            return .failure(JackinProcessError.outputLimitExceeded)
        }
        return .success(JackinProcessResult(status: exitStatus, stdout: stdout, stderr: stderr))
    }
}
