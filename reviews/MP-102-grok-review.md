# MP-102 — Pulse AI adversarial security review (helper + licensing)

Independent review of the privileged helper and the licensing client. Read-only. No product code was changed. No serial was minted, no exploit was run, and no secret, token, or private document store was opened.

## Verdict

| Question | Answer | Confidence |
| --- | --- | --- |
| Is the disabled helper acceptably safe as shipped in v1? | **Yes.** | High |
| Is the helper safe to enable on the path documented in this tree? | **No.** | High |
| Does licensing implement the decided model (14-day full trial, then a free tier; 2 Macs; offline grace as a hard rule; serials as credentials)? | **No.** The client implements a different policy, and the deploy pack is not in this commit. | High for the client. The server pack was not available to review. |
| Overall | **fix-before-enable** | High |

The v1 application target does not compile, bundle, install, or contact the helper. In-app Quit / Force Quit uses `kill(2)` in the user process and does not fall through to the helper. The three High helper findings below are enablement blockers. They are not reachable from the v1 app binary described by `PulseAI.xcodeproj`.

Licensing is present and it does not hold the decided model. Day 14 does not change access. A checksum-valid serial is stored and treated as a permanent full license. Nothing counts Macs. A missed or absent server check is treated as approval, and launch never re-checks. `files/licensing-deploy/` is absent, so no server-side control can be credited. A correct server dropped into that path would still be waived by the client logic below.

No Critical finding. Counts: **Critical 0, High 7, Medium 2, Low 4.**

## Revision and scope

- Repository: `https://github.com/KillShot-dev/pulse-ai`
- Commit reviewed: `b38083b9074ec8a3c0e189eccb7e5f318e2b6dd0` (`b38083b9`, subject `Initial snapshot: Pulse AI v1.1 canonical source`). The requested prefix is present. The review did not move off this tree.
- Requested paths `app/Helper/` and `app/Services/LicenseService.swift` are `Helper/` and `Services/LicenseService.swift` at this commit. There is no `app/` prefix.
- `files/licensing-deploy/` is **absent**. There is no `files/` directory. Per the review instruction, `server/` was not opened and is not used as a substitute.

Decided licensing model used as the ruler:

- 14 days of full access, then a free tier (no silent lockout, no unlimited trial).
- At most 2 Macs, not trivially bypassed.
- Offline grace is a hard rule: a missed check-in cannot waive it.
- Serials are credentials (storage, logging, transmission, replay, brute-force resistance, sharing).

## 1. Helper

### What ships in v1

Disablement is real at this commit.

- The project has one native target, `PulseAI`, an application (`PulseAI.xcodeproj/project.pbxproj:70-75`). `targets` lists only that target (`project.pbxproj:75`).
- `Helper/XPCProtocol.swift` and `Helper/PulseAIHelper.swift` are not `PBXFileReference`s, not in the group tree, and not in the Sources build phase (`project.pbxproj:7-28`, `project.pbxproj:86-87`).
- The Resources phase copies `Resources/Info.plist` only (`project.pbxproj:78-79`). The Guard script only checks that `PulseAI.entitlements` and `Resources/Info.plist` exist (`project.pbxproj:83`). It does not build or copy a helper.
- No LaunchDaemon plist, `MachServices` dictionary, install script, `pkg`/`dmg` project, or `launchctl` invocation exists in the tree. The mach service name and the `SMAppService.daemon(...).register()` call appear only as a constant and as comments (`Helper/XPCProtocol.swift:42`, `Helper/PulseAIHelper.swift:128-131`).
- The app never constructs `NSXPCConnection`. Startup’s disable affordance is a caption, not an action (`Views/StartupView.swift:31-35`). Root-process termination in the UI reports `EPERM` and names the helper as unavailable (`Views/ProcessViews.swift:218-223`). The implementation it calls is `ProcessEngine.terminate`, which is `kill(2)` in-process (`Services/ProcessEngine.swift:230-234`).
- `StartupInventory` reads `SMAppService.loginItem(identifier:).status` for user agents (`Services/StartupInventory.swift:59-66`). It does not call `register()` and it does not reference the helper plist name.

A second `@main` (`PulseHelperMain`, `Helper/PulseAIHelper.swift:125-127`) means adding these files to the app target would fail the link rather than silently embedding a daemon inside `PulseAI.app`. Enabling it requires a new target plus packaging that this project does not contain.

The placeholder check is a real fail-closed control inside the helper, and it is not what makes v1 safe. v1 is safe because this code is not in the built product. See Low-1: nothing in the build fails if a later change adds a helper target.

### XPC authentication and authorization

On an accepted connection the helper does use the audit token, not the pid (`Helper/PulseAIHelper.swift:41-54`), and it rejects the connection while `TEAMIDPLACEHOLDER` remains in the requirement (`Helper/PulseAIHelper.swift:38-40`, `Helper/XPCProtocol.swift:49-50`). Invalid guest, requirement, or signature results return false. That part is the right shape.

The requirement string does not match its own comment. The comment says the rule is Apple-anchored, the bundle-id family, and the Team ID (`Helper/XPCProtocol.swift:44-48`). The string is only:

`anchor apple generic and certificate leaf[subject.OU] = "TEAMIDPLACEHOLDER"`

(`Helper/XPCProtocol.swift:49-50`). There is no `identifier` clause and no Developer ID policy OID. `anchor apple generic` is the third-party Apple anchor: after the placeholder is replaced, a development certificate with that Team ID satisfies it, as does any other binary signed by that team. The helper then exports the whole protocol on that connection (`Helper/PulseAIHelper.swift:113-119`). There is no per-call authorization and no user-intent check the helper can verify. See High-3.

There is no `AuthorizationCreate` / `SMJobBless` path. The only install story is the comment at `Helper/PulseAIHelper.swift:14-23` and `:128-131`: replace the team id, add an `SMAppService` LaunchDaemon, sign it, and obtain MP-013 sign-off. Those steps do not add a bundle-id pin, a root-ownership check, or a helper-issued intent token.

No app-side client exists, so the app also does not pin the helper’s designated requirement on an `NSXPCConnection`. That is correct while disabled. It means the enablement notes are incomplete on both ends of the connection.

### Install, uninstall, privilege boundary, lifetime

- **Install.** Not implemented. No plist, no `register()` call, no copy of a helper binary into `Contents/Library/LaunchDaemons`. `SMAppService` cannot register a daemon this tree does not package.
- **Uninstall.** Not implemented and not described. The comment shows `register()` only (`Helper/PulseAIHelper.swift:128-131`). There is no `unregister()`. See Low-2.
- **Privilege boundary.** The intended process is a LaunchDaemon (root) whose only client check is the code-signing requirement above. The protocol surface itself is narrow: `powerSample`, `thermalDetail`, and `terminateProcessOwnedByRoot` (`Helper/XPCProtocol.swift:17-38`). There is no shell, no file API, and no arbitrary-signal argument. `powerSample` and `thermalDetail` reply with an error and do not sample (`Helper/PulseAIHelper.swift:64-77`). The dangerous primitive is `kill(pid, SIGTERM)` (`Helper/PulseAIHelper.swift:99`).
- **Signal target.** `pid > 1` rejects pid 0, pid 1, and negative pids, so this is not a process-group or “signal every process” call (`Helper/PulseAIHelper.swift:93-96`). It does not check that the target is root-owned, does not record the target’s start time, and does not bind the token to that pid. From a root daemon, `SIGTERM` then applies to user processes and to system processes other than launchd. See High-1.
- **Intent.** The helper never issues a token. The first unused string that parses as a UUID is accepted (`Helper/PulseAIHelper.swift:82-91`). That is caller-minted, not a record of a confirmation dialog. See High-2.
- **Lifetime.** `PulseHelperMain.main` resumes an `NSXPCListener` for `com.metaphasicgroup.pulseai.helper` and parks on `RunLoop.main` (`Helper/PulseAIHelper.swift:125-137`). There is no stop path, idle timeout, or signal handler in the helper. A mach-service listener receives launchd’s jobs only when a plist advertised that service. This tree has no such plist, and `main` does not install one (“no self-install path”, `Helper/PulseAIHelper.swift:131`).

`SecCodeCheckValidity` is called with default flags (`Helper/PulseAIHelper.swift:54`). This review does not claim those flags open a bypass. The authorization gap is the requirement string, which is what the check evaluates.

## 2. MP-013 findings

### Finding A — the helper is not in any Xcode target, so v1 ships it disabled

**Confirm.**

Evidence: one `PBXNativeTarget` (`project.pbxproj:70-72`); helper sources absent from file references and from the Sources phase (`project.pbxproj:7-28`, `project.pbxproj:86-87`); no helper plist in Resources (`project.pbxproj:78-79`); no caller (`Views/StartupView.swift:31-35`, `Views/ProcessViews.swift:218-223`).

**Extend (Low-1).** Disablement is structural omission, not a positive build control. The Guard phase (`project.pbxproj:83`) does not fail if `Helper/` is later added to a target. The `TEAMIDPLACEHOLDER` fail-closed check (`Helper/PulseAIHelper.swift:38-40`) runs only if that binary is built and started, and it stops being a control at the moment enablement step 1 replaces the placeholder (`Helper/PulseAIHelper.swift:15-16`).

### Finding B — no check that the target is root-owned before `SIGTERM`

**Confirm. High-1. Enablement blocker. Not reachable in the v1 target.**

`terminateProcessOwnedByRoot` rejects `pid <= 1` and then calls `kill(pid, SIGTERM)` (`Helper/PulseAIHelper.swift:93-99`). There is no `proc_pidinfo` / uid read, no comparison to uid 0, and no start-time or unique-id capture before the signal. The name and the comment at `Helper/PulseAIHelper.swift:97-98` state a root-owned, SIGTERM-only policy. The code enforces only the signal number and `pid > 1`.

**Extend.** The accepted pid is not tied to the process the user saw. The intent token is not bound to that pid either (`Helper/PulseAIHelper.swift:79-91`), so the pid in the call is whatever the XPC client sends. A root helper can therefore `SIGTERM` a non-root process or a system daemon other than pid 1. Pid reuse between a UI selection and the signal is unmitigated because nothing records identity at decision time.

### Finding C — the intent token is self-minted, so it proves no user intent

**Confirm. High-2. Enablement blocker. Not reachable in the v1 target.**

The protocol comment says the token is a one-shot UUID from the confirmation dialog and that the helper tracks issued tokens (`Helper/XPCProtocol.swift:31-33`). The implementation’s comment says the same (`Helper/PulseAIHelper.swift:82-83`). The helper has no issue API. It inserts the presented string into an in-memory set and accepts it when the string is new and `UUID(uuidString:)` succeeds (`Helper/PulseAIHelper.swift:84-91`). Any client that passed `ClientValidator` can present a new UUID and a pid of its choosing. Replay rejection only stops reuse of that same string inside this process lifetime. A restart clears the set. A new UUID never needed to be in the set.

**Extend.** The insert happens before the UUID check (`Helper/PulseAIHelper.swift:84-89`). Strings that are not UUIDs are stored and then rejected. The set is unbounded. That is a local memory sink if the daemon is running; it is not an authorization bypass. The set is also process-global across every accepted connection (`Helper/PulseAIHelper.swift:60-62`, `:111`), which is fine for replay bookkeeping and irrelevant while any fresh UUID is proof enough.

## 3. Licensing

The client’s stated policy is the opposite of the decided model. The file header says full features from first launch, a reminder after the grace window, and “v1 never hard-locks” (`Services/LicenseService.swift:24-26`). It also says validation is local-first and that v1 does not call the network (`Services/LicenseService.swift:28-32`). The shipping app constructs `LicenseService()` with the default validator (`PulseAIApp.swift:13`), which is `LocalOnlyValidationService` (`Services/LicenseService.swift:43-46`, `:110`).

`LicenseState` has `.trial`, `.full`, and `.locked`. `.locked` is documented as reserved (`Models/Models.swift:273-279`). `isFull` is true only for `.full` (`Models/Models.swift:281`). No view changes capability based on that flag. The footer treats every non-full state as an ongoing full trial (`Views/ContentView.swift:73-74`).

### Trial, then free tier

**Does not hold. High-4.**

- `trialGraceDays` is 14 (`Services/LicenseService.swift:105`).
- The only consumer of that number is `shouldShowTrialReminder` (`Services/LicenseService.swift:118-121`). Nothing in the tree reads `shouldShowTrialReminder`.
- `restore()`, `activate()`, and `deactivate()` set `.trial` or `.full` only (`Services/LicenseService.swift:174`, `:189`, `:195-201`). No path assigns `.locked`. There is no free-tier case.
- `daysSinceFirstLaunch()` stores a `Date` under `com.metaphasicgroup.pulseai.firstLaunchDate` in `UserDefaults` (`Services/LicenseService.swift:107`, `:204-210`). Deleting that key or moving the clock changes the day count. The day count does not gate features, so the bypass is of a reminder that nothing shows. It cannot carry a hard 14-day boundary.
- Settings copy for `.locked` says monitoring would continue read-only (`Views/SettingsView.swift:74-77`). No view implements a reduced mode. The same switch is also grouped so the trial paragraph is the branch for both `.trial` and `.locked`, and `license.state == .trial` does not compile against an associated-value case (`Views/SettingsView.swift:74-75`).

There is no silent lockout. Access stays full. That is an unlimited trial, which the decided model forbids.

### 2-Mac limit

**Does not hold. High-6. Trivially bypassed.**

The activation record is the serial string in the keychain (`Services/LicenseService.swift:55-88`, `:172-174`). There is no hardware id, no seat count, no install id, and no second-Mac comparison. `kSecAttrAccessibleWhenUnlockedThisDeviceOnly` (`Services/LicenseService.swift:81-83`) keeps that item off iCloud Keychain. It does not limit how many Macs will accept the same serial. `activate` on each Mac is a local checksum check plus a keychain write (`Services/LicenseService.swift:164-175`). Typing the serial again, or writing another checksum-valid serial, activates another machine. Revocation on one Mac does not touch another: deactivation deletes the local item and ignores the remote result (`Services/LicenseService.swift:186-190`).

### Offline grace as a hard rule

**Does not hold. High-7.**

`activate` blocks only when `validateRemotely` returns `false`. `nil` falls through to the local checksum and a full license (`Services/LicenseService.swift:167-174`). The shipped validator always returns `nil` (`Services/LicenseService.swift:44`). The comment defines `nil` as “no server configured / unreachable” and says local checks then decide (`Services/LicenseService.swift:167-168`). A missed check-in is an approval.

`restore()` never calls the validator. A checksum-valid keychain value becomes `.full` for every later launch (`Services/LicenseService.swift:195-199`). There is no last-success timestamp, no grace deadline, and no expiry. `LicensingAPI.baseURLString` is unused (`Services/LicenseService.swift:48-51`). The only `URLSession` in the app target is the loopback engine client (`Services/AIEngines.swift`), which is outside this licensing path. README’s “optional license check … roughly weekly” that “sends the serial and a random per-install ID” (`README.md:89-91`) has no implementation in `LicenseService`.

Because fail-open is in `activate` and `restore` never re-checks, attaching a strict server later does not create a hard grace rule until this client changes.

### Serials as credentials

**Does not hold. High-5, with Medium-1 and Medium-2.**

What is in good shape on the client:

- The serial is not written to `UserDefaults` or to a file by `LicenseService`. The keychain item is a generic password, ThisDeviceOnly on add (`Services/LicenseService.swift:59-88`).
- `LicenseService` does not log the serial. Activate/deactivate failures return `false` without embedding the value (`Services/LicenseService.swift:164-190`).
- v1 does not transmit the serial. The remote seam exists, and the default implementation drops the argument (`Services/LicenseService.swift:43-46`).
- Local deactivation requires the presented string to equal the stored serial (`Services/LicenseService.swift:183-185`).

What fails the credential bar:

- **Forgery / brute force (High-5).** Local `validate` is documented as a typo check (`Services/LicenseService.swift:16-17`) and then used as authorization. The checksum is an unkeyed weighted sum modulo the alphabet size (`Services/LicenseService.swift:137-146`). `makeSerial` is a public function on the client that appends the check character and formats a serial `validate` will accept (`Services/LicenseService.swift:148-155`). No secret, no server MAC, no attempt counter. Rate limiting would not repair an unkeyed checksum. `activate` writes any such serial and sets `.full` (`Services/LicenseService.swift:164-175`). `restore` will honor it forever (`Services/LicenseService.swift:195-199`). Sharing is unlimited for the same reason as High-6: the value is a bearer token the client never binds to a machine.
- **Replay.** There is no nonce, challenge, or expiry. Re-entering a serial is a successful activation. That is the 2-Mac bypass.
- **Transmission.** Not happening in this tree. SECURITY.md’s claim that the call is stubbed behind `LicenseServerChecking` (`SECURITY.md:52-56`) names a type this file does not declare. The actual type is `SerialValidationService`. The production URL is a constant with no caller.
- **Storage residue (Medium-2).** The full serial is `@Published` (`Services/LicenseService.swift:101`). The header says keychain failures never surface the serial (`Services/LicenseService.swift:21-22`). The service publishes it to the SwiftUI graph. Settings expects `storedSerialMasked` and `fullSerialForDeactivation`, which do not exist (`Views/SettingsView.swift:61-69`). The update path in `write` replaces `kSecValueData` and does not re-set `kSecAttrAccessibleWhenUnlockedThisDeviceOnly` (`Services/LicenseService.swift:84-88`). The first add does set it.
- **Seat release (Medium-1).** `deactivate` discards `deactivateRemotely` (`Services/LicenseService.swift:186`). The stub returns `true` without a network call (`Services/LicenseService.swift:45`). A later server that refused the release, or that was unreachable, would still clear the local license and report success to a caller that checked the `Bool`. Seat count cannot stay honest under that rule.
- **UI is not a second implementation.** `Views/SettingsView.swift:66-87` calls `activate(serial:)` and `deactivate(serial:)`. The service methods are `activate(_:)` and `deactivate(presenting:)` (`Services/LicenseService.swift:164`, `:183`). Together with the missing properties and the `.trial` equality test, the license screen does not type-check against the service. The behavior under review is the service the app constructs, not a hidden stricter UI. See Low-4.

Server claims in `SECURITY.md:27-29` and `:84-88` (hash-only storage, webhook HMAC, per-IP rate limit, mode 0600) were **not** checked. The deploy pack they would have to live in is not at `files/licensing-deploy/`, and `server/` was left unread on purpose. Those claims must not be treated as reviewed.

## 4. Graded findings

| ID | Sev | Where it applies | Finding | Location |
| --- | --- | --- | --- | --- |
| High-1 | High | Enablement. Not in the v1 binary. | `SIGTERM` is sent with no proof the target is root-owned and no process identity (uid, start time). `pid > 1` still includes user and system processes. Confirms MP-013. Token is not bound to the pid. | `Helper/PulseAIHelper.swift:79-99` |
| High-2 | High | Enablement. Not in the v1 binary. | Intent token is any unused UUID the caller presents. The helper never issues tokens, so the token is not user intent. In-memory replay state is cleared on restart. Non-UUID strings are inserted before rejection, so the set can grow without bound while the daemon runs. Confirms MP-013. | `Helper/PulseAIHelper.swift:60-62`, `:82-91`; claim at `Helper/XPCProtocol.swift:31-33` |
| High-3 | High | Enablement. Not in the v1 binary. | Client rule is Team ID only, under `anchor apple generic`. No bundle identifier and no Developer ID constraint. After the placeholder is replaced, any binary signed by that team, including a development cert, is an authorized client of the root helper. The comment describes a bundle-id pin the string does not contain. | `Helper/XPCProtocol.swift:44-50`; enforced at `Helper/PulseAIHelper.swift:34-55`, `:113-119` |
| High-4 | High | Present in v1. | Trial stays full-featured past day 14. Nothing reads the 14-day reminder, nothing assigns `.locked`, and no free tier exists. The day count is a user-writable `UserDefaults` date. This is an unlimited trial, not a silent lockout. | `Services/LicenseService.swift:24-26`, `:104-121`, `:195-210`; `Models/Models.swift:273-281`; `Views/ContentView.swift:73-74` |
| High-5 | High | Present in v1. | A serial is authorized by an unkeyed checksum. `makeSerial` builds values `validate` accepts. The default remote check returns `nil`, and `nil` does not block. `restore` promotes any stored checksum-valid serial to `.full` with no server, no expiry, and no machine binding. Brute-force resistance is absent because the check is public and unkeyed. | `Services/LicenseService.swift:16-17`, `:43-46`, `:125-175`, `:195-199`; wired at `PulseAIApp.swift:13` |
| High-6 | High | Present in v1. | The 2-Mac limit is not implemented. The same bearer serial (or a new checksum-valid one) activates each Mac locally. ThisDeviceOnly does not count seats. Deactivation is local. | `Services/LicenseService.swift:77-88`, `:164-190` |
| High-7 | High | Present in v1. | Offline grace is fail-open. Unreachable and “no opinion” are the same `nil`, and `nil` becomes a full license. Later launches do not check in. There is no grace deadline to expire. A missed check-in waives server authority. | `Services/LicenseService.swift:28-32`, `:44`, `:48-51`, `:167-174`, `:195-199` |
| Medium-1 | Medium | Present in v1. Latent once a server exists. | Remote deactivation’s result is discarded. Local delete still returns success. A server seat count cannot be kept in step with the client. | `Services/LicenseService.swift:45`, `:183-190` |
| Medium-2 | Medium | Present in v1. | The full serial is published on the service. The keychain update does not re-assert ThisDeviceOnly. The UI’s masked-serial properties are not on the service. | `Services/LicenseService.swift:21-22`, `:84-88`, `:101`; `Views/SettingsView.swift:61-69` |
| Low-1 | Low | v1 packaging. | “Disabled” is true because the helper is outside the only target, not because the build enforces that. The Guard script does not keep it out. | `PulseAI.xcodeproj/project.pbxproj:70-75`, `:83`, `:86-87` |
| Low-2 | Low | Enablement checklist. | Install is a comment that calls `register()`. Uninstall is unspecified. The helper target’s hardened runtime and entitlements are not in the project. The app target’s hardened runtime does not cover a target that does not exist. | `Helper/PulseAIHelper.swift:14-23`, `:128-131`; app setting at `project.pbxproj:93-94` |
| Low-3 | Low | Docs versus this tree. | README describes a weekly license check that sends the serial and a per-install id. SECURITY.md names `LicenseServerChecking` and says license state is in the keychain. The client stores the serial only, keeps state in memory, and does not call the endpoint. | `README.md:89-91`; `SECURITY.md:52-59`; `Services/LicenseService.swift:48-51`, `:195-201` |
| Low-4 | Low | License UI. | Settings does not type-check against `LicenseService` (`activate(serial:)`, `deactivate(serial:)`, missing mask properties, `== .trial` on an associated-value case). The UI is not a hidden enforcement path. | `Views/SettingsView.swift:61-87`; `Services/LicenseService.swift:164`, `:183` |

## 5. Controls that hold

- v1’s only target does not contain the helper, and the app has no XPC client and no daemon registration.
- Helper protocol has three methods, no shell, and no file access (`Helper/XPCProtocol.swift:14-16`, `:17-38`).
- `pid > 1` blocks pid 0, pid 1, and negative pids (`Helper/PulseAIHelper.swift:93-96`). The helper’s signal is `SIGTERM` only (`Helper/PulseAIHelper.swift:99`).
- Client identity uses the audit token, and the placeholder team id fails closed (`Helper/PulseAIHelper.swift:38-54`).
- `powerSample` / `thermalDetail` return errors (`Helper/PulseAIHelper.swift:64-77`).
- In-app termination does not escalate through the helper (`Services/ProcessEngine.swift:230-234`, `Views/ProcessViews.swift:218-223`).
- A remote `false` would block activation (`Services/LicenseService.swift:169-170`). The shipping validator never produces it.
- The serial is not logged by `LicenseService` and is not placed in `UserDefaults`. The keychain add uses ThisDeviceOnly (`Services/LicenseService.swift:81-83`).

## 6. What was reviewed, what was missing, what was out of scope

Reviewed at `b38083b9074ec8a3c0e189eccb7e5f318e2b6dd0`:

- `Helper/XPCProtocol.swift`, `Helper/PulseAIHelper.swift`, `Helper/README.md`
- `Services/LicenseService.swift`
- Wiring and policy consumers required to judge enablement and the license model: `PulseAI.xcodeproj/project.pbxproj`, `PulseAI.entitlements`, `Resources/Info.plist`, `PulseAIApp.swift` (construction of `LicenseService`), `Models/Models.swift` (`LicenseState`), `Views/ContentView.swift` (license footer), `Views/SettingsView.swift` (license section), `Views/StartupView.swift`, `Views/ProcessViews.swift` (terminate note), `Services/ProcessEngine.swift` (`terminate`), `Services/StartupInventory.swift` (`SMAppService` status read)
- Claims about these components in `README.md` and `SECURITY.md`, compared with the code. Those documents were not treated as evidence that a server behaves as described.

Missing:

- `files/licensing-deploy/` is not in this commit. Server enforcement of seats, offline grace, hash-only storage, rate limits, and webhook verification was not reviewed. Do not read the High licensing findings as a verdict on an unseen server. They are a verdict on the client that ships, which does not consult one.

Out of scope:

- Full-tree review (MP-016). Engines, history, model library, signing verdicts, metrics, and the rest of the UI were not audited. `Services/AIEngines.swift` was only checked far enough to see that its `URLSession` is not the license client.
- `server/` is present in the tree listing and was not read, because the instruction was to avoid substituting some other server for the missing deploy pack.
- No build, no runtime, no codesign, no keychain, no network. Supermemory was unavailable and Adapter was not authenticated. No private docs folder or secret store was opened.

This review does not include a patch set.
