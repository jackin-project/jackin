// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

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
    static let defaultMaxOutputBytes = 8 * 1024 * 1024
    static let defaultMaxStderrBytes = 1024 * 1024

    let maxOutputBytes: Int
    let maxStderrBytes: Int

    init(maxOutputBytes: Int = defaultMaxOutputBytes, maxStderrBytes: Int = defaultMaxStderrBytes) {
        self.maxOutputBytes = maxOutputBytes
        self.maxStderrBytes = maxStderrBytes
    }

    func run(
        executable: String,
        arguments: [String],
        environment: [String: String],
        timeout: Duration
    ) async throws -> JackinProcessResult {
        try Task.checkCancellation()

        let process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = arguments
        process.environment = environment

        let stdoutPipe = Pipe()
        let stderrPipe = Pipe()
        process.standardOutput = stdoutPipe
        process.standardError = stderrPipe
        process.standardInput = FileHandle.nullDevice

        final class CollectorState: @unchecked Sendable {
            private let lock = OSAllocatedUnfairLock()
            private var stdout = Data()
            private var stderr = Data()
            private var overflowed = false
            private var finished = false
            private var exitStatus: Int32 = 0
            private var continuation: CheckedContinuation<Result<JackinProcessResult, Error>, Never>?

            func appendStdout(_ chunk: Data, cap: Int, onOverflow: () -> Void) {
                let exceeded: Bool = lock.withLock {
                    guard !overflowed else { return false }
                    if stdout.count + chunk.count > cap {
                        overflowed = true
                        return true
                    }
                    stdout.append(chunk)
                    return false
                }
                if exceeded { onOverflow() }
            }

            func appendStderr(_ chunk: Data, cap: Int) {
                lock.withLock {
                    guard stderr.count < cap else { return }
                    let remaining = cap - stderr.count
                    stderr.append(chunk.prefix(remaining))
                }
            }

            func wait(_ continuation: CheckedContinuation<Result<JackinProcessResult, Error>, Never>) {
                let immediate: Result<JackinProcessResult, Error>? = lock.withLock {
                    if finished {
                        return overflowed
                            ? .failure(JackinProcessError.outputLimitExceeded)
                            : .success(JackinProcessResult(status: exitStatus, stdout: stdout, stderr: stderr))
                    }
                    self.continuation = continuation
                    return nil
                }
                if let immediate { continuation.resume(returning: immediate) }
            }

            func finish(status: Int32) {
                let (continuation, result): (CheckedContinuation<Result<JackinProcessResult, Error>, Never>?, Result<JackinProcessResult, Error>) = lock.withLock {
                    guard !finished else {
                        return (nil, .failure(JackinProcessError.outputLimitExceeded))
                    }
                    finished = true
                    exitStatus = status
                    let target = self.continuation
                    self.continuation = nil
                    if overflowed {
                        return (target, .failure(JackinProcessError.outputLimitExceeded))
                    }
                    return (target, .success(JackinProcessResult(status: status, stdout: stdout, stderr: stderr)))
                }
                continuation?.resume(returning: result)
            }

            func fail(_ error: Error) {
                let continuation: CheckedContinuation<Result<JackinProcessResult, Error>, Never>? = lock.withLock {
                    guard !finished else { return nil }
                    finished = true
                    let target = self.continuation
                    self.continuation = nil
                    return target
                }
                continuation?.resume(returning: .failure(error))
            }
        }

        let state = CollectorState()
        let maxOut = maxOutputBytes
        let maxErr = maxStderrBytes

        stdoutPipe.fileHandleForReading.readabilityHandler = { handle in
            let chunk = handle.availableData
            if chunk.isEmpty {
                handle.readabilityHandler = nil
                return
            }
            state.appendStdout(chunk, cap: maxOut) {
                process.terminate()
            }
        }
        stderrPipe.fileHandleForReading.readabilityHandler = { handle in
            let chunk = handle.availableData
            if chunk.isEmpty {
                handle.readabilityHandler = nil
                return
            }
            state.appendStderr(chunk, cap: maxErr)
        }

        process.terminationHandler = { terminated in
            stdoutPipe.fileHandleForReading.readabilityHandler = nil
            stderrPipe.fileHandleForReading.readabilityHandler = nil
            let tailOut = (try? stdoutPipe.fileHandleForReading.readToEnd()) ?? Data()
            if !tailOut.isEmpty {
                state.appendStdout(tailOut, cap: maxOut) {}
            }
            let tailErr = (try? stderrPipe.fileHandleForReading.readToEnd()) ?? Data()
            if !tailErr.isEmpty {
                state.appendStderr(tailErr, cap: maxErr)
            }
            state.finish(status: terminated.terminationStatus)
        }

        do {
            try process.run()
        } catch {
            stdoutPipe.fileHandleForReading.readabilityHandler = nil
            stderrPipe.fileHandleForReading.readabilityHandler = nil
            throw JackinProcessError.launchFailed(error.localizedDescription)
        }

        let timeoutTask = Task {
            try await Task.sleep(for: timeout)
            if process.isRunning {
                process.terminate()
                state.fail(JackinProcessError.timedOut)
            }
        }

        let outcome = await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                state.wait(continuation)
            }
        } onCancel: {
            if process.isRunning {
                process.terminate()
            }
            state.fail(CancellationError())
        }
        timeoutTask.cancel()
        return try outcome.get()
    }
}
