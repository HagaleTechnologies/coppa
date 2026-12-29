# coppa Kotlin sample

A Kotlin host for coppa's C library (`libcoppa_ffi`), for app authors who embed the modem on
Android or on a desktop JVM (COP-171). It shows three things:

- **A binding.** `CoppaNative.kt` maps the C functions with JNA direct mapping. `Coppa.kt`
  wraps them in `CoppaEngine` (encode and decode) and `CoppaLink` (a connected link), and
  refuses a library whose C ABI is not 1.x with x >= 3.
- **The exercise.** `LinkExercise` encodes a message to PCM and decodes it back, then runs two
  links (N0AAA calls N0BBB) over an in-memory cable and prints each state change and event.
- **Keeping coppa off the audio thread.** `ModemPump` sits between an audio callback and a
  link. `DeadlineBench` runs the ticket's 2 KB transfer with 20 ms callbacks and records how
  long each callback took.

`lib/` is the Kotlin/JVM library and its tests. It builds and runs on a desktop with no
Android SDK. The Android app that runs the same exercise on a phone or an emulator is not in
the repository yet, and neither are the CI jobs that would run the sample on an emulator
(`docs/LIMITATIONS.md`, section "COP-171 mobile libraries").

## Build and test on a desktop JVM

You need JDK 17 or later, Gradle 9.7.1 and the library built from this repository:

```sh
cargo build -p coppa-ffi                       # target/debug/libcoppa_ffi.so
tools/ffi/install-gradle.sh /tmp/gradle        # prints /tmp/gradle/gradle-9.7.1/bin
export PATH="/tmp/gradle/gradle-9.7.1/bin:$PATH"
gradle -p bindings/kotlin-sample/lib test -PcoppaLibDir="$PWD/target/debug"
```

The build looks for the library in `-PcoppaLibDir`, then `COPPA_LIB_DIR`, then
`target/release` if it holds `libcoppa_ffi.so`, then `target/debug`. There is no Gradle
wrapper in the repository: the wrapper jar is Gradle's code, and the clean-room policy needs
the owner's approval before copied code is committed. Run `gradle wrapper --gradle-version
9.7.1` once if you want one; `.gitignore` keeps it out of commits.

Expected output of the exercise (`ExerciseTest.linkExercisePrintsTheExpectedLines`):

```text
coppa 0.21.0, C ABI 1.3
encode: 23 bytes -> 37800 samples (0.79 s at 48 kHz) at level 4
decode: hello over a coppa link
N0AAA state connecting
N0BBB state connecting
N0AAA state connected
N0AAA connected to N0BBB
N0BBB state connected
N0BBB connected to N0AAA
N0BBB received 23 bytes: hello over a coppa link
N0AAA state disconnecting
N0AAA state idle
N0AAA disconnected (local)
N0BBB state idle
N0BBB disconnected (remote)
```

At speed levels 1-4 the decoder returns a frame only after 20 ms more audio follows it, so
`encodeDecode` feeds up to five silent 960-sample blocks after the encoded samples.

## Use it in an Android app

Add the release AAR and JNA to the app module and keep the APK to the AAR's two ABIs:

```kotlin
android {
    defaultConfig {
        minSdk = 24
        ndk { abiFilters += listOf("arm64-v8a", "x86_64") }
    }
}
dependencies {
    implementation(files("libs/coppa-ffi-<version>-android.aar"))
    implementation("net.java.dev.jna:jna:5.19.1@aar")
}
```

Then copy the six files under `lib/src/main/kotlin` into the app, or include `lib` as a
composite build. The binding refuses a 32-bit process, because it maps `uintptr_t` to
`Long`:

```text
coppa: this sample supports 64-bit processes only (arm64-v8a, x86_64)
```

## Keeping coppa off the audio thread

```kotlin
checkAbi()                                       // throws CoppaException unless C ABI 1.x with x >= 3
val caller = CoppaLink(callsign = "N0AAA", speedLevel = 4)
val pump = ModemPump(caller)                     // prefillBlocks = 6, capacityBlocks = 16
pump.start()
val keyTransmitter = pump.audioCallback(input, output, frames)   // audio thread
pump.connect("N0BBB")                            // any other thread; the worker dials on its clock
var event = caller.nextEvent()
while (event == null) {                          // send needs a connected link: wait for the event
    Thread.sleep(20)
    event = caller.nextEvent()
}
check(event is LinkEvent.Connected) { "no link: $event" }
caller.send("hello".toByteArray())
pump.disconnect()
// ...once the disconnected event has arrived:
pump.stop()                                      // the worker may be inside coppa until this returns
caller.close()                                   // only after pump.stop()
```

The rules `ModemPump` follows:

- The audio callback never calls coppa. It copies samples into and out of two lock-free
  rings, signals the worker and returns. Ring overflow and underflow are counted
  (`droppedCallbacks`, `lateCallbacks`), never waited on. It allocates nothing
  (`ModemPumpTest.audioCallbackAllocatesNothing`).
- The worker thread is the only caller of `coppa_link_process`. Its `now_ms` is the audio
  clock: blocks processed times 20 ms.
- `coppa_link_connect` and `coppa_link_disconnect` take a `now_ms` too, so `pump.connect` and
  `pump.disconnect` queue them for the worker, which runs them with its clock.
- `send`, `recv`, `nextEvent`, `state` and `pending` take no clock. Call them on the
  `CoppaLink` from any thread but the audio thread. They wait only on the link's lock, which
  the worker holds for one block at a time.
- `send` needs a connected link. `pump.connect` only queues the call for the worker, so wait
  for `LinkEvent.Connected` from `nextEvent()` first. Until then `send` throws
  `CoppaException` (`link is not connected`).
- Stop the pump (`pump.stop()`) before closing the link: until then the worker may be inside
  `coppa_link_process`, and closing a link while a call on it runs is a use-after-free.
  `stop()` waits for the worker even if the calling thread is interrupted, and leaves the
  interrupt set.
- The TX ring starts with 6 silent blocks (120 ms), so the worker may stall for up to 120 ms
  before a callback finds no audio. Each block adds 20 ms of delay each way.

Where an app connects `audioCallback`: an AAudio or Oboe data callback through the NDK, or a
loop around `AudioRecord` and `AudioTrack`, at 48 kHz mono float. coppa runs at 48 kHz only.
The sample does no audio I/O itself: in the bench a clock thread stands in for the sound card.

## Audio deadline

The bench runs the ticket's scenario: two `ModemPump`s, a clock thread that calls each pump's
audio callback with 960 samples (20 ms at 48 kHz) every 20 ms of real time, and a 2048-byte
transfer at level 4 from N0AAA to N0BBB. `verdict=PASS` means every byte arrived intact, every
callback took under 20,000 µs, no callback found the TX ring short (`late_callbacks=0`) and no
callback found the RX ring full (`dropped_callbacks=0`). `worker_*` is the cost of each
`coppa_link_process` call: what a callback would pay if it called coppa itself.

| Where | Device | OS | Callback worst | Late / dropped | Worker worst (`coppa_link_process`) | Worker calls over 20 ms | Verdict |
|---|---|---|---|---|---|---|---|
| Desktop JVM, measured 2026-12-27 | AMD Ryzen 9 5950X 16-Core Processor | Linux 6.8.0-151-generic, JDK 21.0.11 | 1577.0 µs | 0 / 0 | 17112.8 µs | 0 | PASS |
| Mid-range Android phone | Not measured yet (COP-340) | | | | | | |

Bench line of the desktop run (`-Pcoppa.bench=true -Pcoppa.requireDeadline=true`, against
`target/release`):

```text
coppa-deadline-bench v1 platform=jvm device=AMD_Ryzen_9_5950X_16-Core_Processor os=Linux_6.8.0-151-generic cpu=amd64 level=4 bytes=2048 delivered=2048 intact=true paced=true callback_frames=960 prefill_blocks=6 callbacks=4452 callback_avg_us=24.1 callback_worst_us=1577.0 late_callbacks=0 dropped_callbacks=0 worker_calls=4452 worker_avg_us=322.8 worker_p99_us=3571.9 worker_worst_us=17112.8 worker_over_20ms=0 clock_late_worst_us=3255.7 airtime_s=41.7 verdict=PASS
```

Commands:

```text
# Desktop JVM
cargo build -p coppa-ffi --release
gradle -p bindings/kotlin-sample/lib test -Pcoppa.bench=true -Pcoppa.requireDeadline=true
```

The phone row waits for COP-340: no container or CI runner holds a phone. The JVM worst worker
call (17.1 ms) is close to the 20 ms period, which is why the sample keeps it off the audio
thread.

## Licences

The sample is MIT or Apache-2.0, as coppa is. JNA is used under its Apache-2.0 option.
