/*
 * COP-309: a C host holds a call while the channel is busy, through
 * coppa_link_set_busy_wait and coppa_link_channel_busy (ABI 1.3).
 *
 * Checks the null-link errors with their coppa_last_error() text, that a
 * link built from the existing coppa_link_config_t reads clear at first and
 * after a quiet noise bed, and that the setter returns COPPA_OK. Then a
 * second link (N0CCC calling N0DDD, which never answers) generates one real
 * CONNECT request, and N0AAA hears that audio repeated after the bed. Once
 * N0AAA's detector reads busy, it dials N0BBB with a 200 ms wait while the
 * frame audio keeps playing: it must key nothing and end the call with one
 * DISCONNECTED event for N0BBB with reason COPPA_LINK_REASON_CHANNEL_BUSY.
 * Exits 1 at the first mismatch.
 * Builds as C11 and as C++17 with -Wall -Wextra -Wpedantic -Werror; CI runs
 * both (.github/workflows/ci.yml).
 */
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "coppa.h"

#define BLOCK 960
#define TICK_MS 20
#define BED_TICKS 100           /* 2 s of quiet bed before the frame */
#define MAX_FRAME (48000 * 10)  /* room for 10 s of frame audio */
#define MAX_BUSY_TICKS 500      /* 10 s of frame audio to read busy */
#define MAX_WAIT_TICKS 150      /* 3 s for a 200 ms bound to run out */
#define BUSY_WAIT_MS 200u

static int passed = 0;
static float frame[MAX_FRAME];
static size_t frame_len = 0;
static size_t frame_pos = 0;
static uint32_t seed = 12345u;

/* Check a return code and, when expect is not NULL, the last error text. */
static int check_rc(const char *label, int32_t rc, int32_t want, const char *expect) {
  const char *err = coppa_last_error();
  printf("%s: rc=%d err=%s\n", label, (int)rc, err ? err : "(no error)");
  if (rc != want) {
    fprintf(stderr, "FAIL: %s returned %d, expected %d\n", label, (int)rc, (int)want);
    return 0;
  }
  if (expect != NULL && (err == NULL || strcmp(err, expect) != 0)) {
    fprintf(stderr, "FAIL: %s: expected error %s\n", label, expect);
    return 0;
  }
  passed++;
  return 1;
}

static int check(const char *label, int ok) {
  printf("%s: %s\n", label, ok ? "ok" : "FAIL");
  if (!ok) {
    fprintf(stderr, "FAIL: %s\n", label);
    return 0;
  }
  passed++;
  return 1;
}

static coppa_link_t *make_link(const char *callsign) {
  coppa_link_config_t cfg;
  coppa_link_t *link;
  memset(&cfg, 0, sizeof cfg);
  cfg.struct_size = (uint32_t)sizeof cfg;
  cfg.callsign = callsign;
  link = coppa_link_new(&cfg);
  if (link == NULL) {
    const char *err = coppa_last_error();
    fprintf(stderr, "coppa_link_new(%s) failed: %s\n", callsign, err ? err : "?");
  }
  return link;
}

/* Seeded white noise far below the frame's level. */
static void quiet_block(float *out) {
  int i;
  for (i = 0; i < BLOCK; i++) {
    seed = seed * 1664525u + 1013904223u;
    out[i] = ((float)(seed >> 8) / 16777216.0f - 0.5f) * 0.002f;
  }
}

/* The next block of the recorded frame, looping with no gap. */
static void frame_block(float *out) {
  int i;
  for (i = 0; i < BLOCK; i++) {
    out[i] = frame[frame_pos];
    frame_pos = (frame_pos + 1) % frame_len;
  }
}

/* Record N0CCC's first CONNECT request to N0DDD (nobody answers). */
static int record_frame(void) {
  static float tx[BLOCK];
  coppa_link_t *gen = make_link("N0CCC");
  uint64_t tick;
  int started = 0;
  if (gen == NULL)
    return 0;
  if (coppa_link_connect(gen, "N0DDD", 0) != COPPA_OK) {
    fprintf(stderr, "generator connect failed: %s\n", coppa_last_error());
    return 0;
  }
  for (tick = 0; tick < 500; tick++) {
    size_t active = 0;
    if (coppa_link_process(gen, tick * TICK_MS, NULL, 0, tx, BLOCK, &active) != COPPA_OK) {
      fprintf(stderr, "generator process failed: %s\n", coppa_last_error());
      return 0;
    }
    if (active > 0) {
      started = 1;
      if (frame_len + active > MAX_FRAME) {
        fprintf(stderr, "frame longer than %d samples\n", MAX_FRAME);
        return 0;
      }
      memcpy(frame + frame_len, tx, active * sizeof tx[0]);
      frame_len += active;
    }
    if (started && active < BLOCK)
      break;
  }
  coppa_link_destroy(&gen);
  printf("recorded a %.2f s CONNECT request\n", (double)frame_len / 48000.0);
  return frame_len > 0;
}

int main(void) {
  static float rx[BLOCK], tx[BLOCK];
  coppa_link_event_t ev;
  coppa_link_t *a;
  uint64_t tick = 0;
  uint64_t dial_ms;
  uint64_t end;
  size_t active;
  int keyed = 0;
  int busy = 0;
  int events = 0;
  int32_t rc;

  if (!check("COPPA_LINK_REASON_CHANNEL_BUSY == 6", COPPA_LINK_REASON_CHANNEL_BUSY == 6))
    return 1;
  if (!check("library ABI is 1.3 or a later minor",
             (coppa_abi_version() >> 16) == 1 && (coppa_abi_version() & 0xFFFF) >= 3))
    return 1;
  if (!check_rc("coppa_link_set_busy_wait(NULL)", coppa_link_set_busy_wait(NULL, BUSY_WAIT_MS),
                COPPA_ERR_NULL_ARG, "coppa_link_set_busy_wait: link is null"))
    return 1;
  if (!check_rc("coppa_link_channel_busy(NULL)", coppa_link_channel_busy(NULL),
                COPPA_ERR_NULL_ARG, "coppa_link_channel_busy: link is null"))
    return 1;

  if (!record_frame())
    return 1;

  /* The existing config, unchanged: the wait is set separately. */
  a = make_link("N0AAA");
  if (a == NULL)
    return 1;
  if (!check_rc("coppa_link_channel_busy(new link)", coppa_link_channel_busy(a), 0, NULL))
    return 1;
  if (!check_rc("coppa_link_set_busy_wait(200)", coppa_link_set_busy_wait(a, BUSY_WAIT_MS),
                COPPA_OK, NULL))
    return 1;

  for (; tick < BED_TICKS; tick++) {
    quiet_block(rx);
    if (coppa_link_process(a, tick * TICK_MS, rx, BLOCK, tx, BLOCK, NULL) != COPPA_OK) {
      fprintf(stderr, "coppa_link_process failed: %s\n", coppa_last_error());
      return 1;
    }
  }
  if (!check_rc("coppa_link_channel_busy(after quiet bed)", coppa_link_channel_busy(a), 0, NULL))
    return 1;

  /* The other station's frame plays until the detector reads busy. */
  for (end = tick + MAX_BUSY_TICKS; tick < end && !busy; tick++) {
    frame_block(rx);
    if (coppa_link_process(a, tick * TICK_MS, rx, BLOCK, tx, BLOCK, NULL) != COPPA_OK) {
      fprintf(stderr, "coppa_link_process failed: %s\n", coppa_last_error());
      return 1;
    }
    rc = coppa_link_channel_busy(a);
    if (rc < 0) {
      fprintf(stderr, "coppa_link_channel_busy failed: %s\n", coppa_last_error());
      return 1;
    }
    busy = rc == 1;
  }
  printf("busy after %.2f s of frame audio\n", (double)((tick - BED_TICKS) * TICK_MS) / 1000.0);
  if (!check("detector reads busy during the frame", busy))
    return 1;

  dial_ms = tick * TICK_MS;
  if (!check_rc("coppa_link_connect(N0BBB) while busy", coppa_link_connect(a, "N0BBB", dial_ms),
                COPPA_OK, NULL))
    return 1;
  if (!check("state is CONNECTING", coppa_link_state(a) == COPPA_LINK_STATE_CONNECTING))
    return 1;

  /* The frame keeps playing; the 200 ms bound runs out before the channel
   * can clear and hold clear. */
  for (end = tick + MAX_WAIT_TICKS; tick < end && events == 0; tick++) {
    frame_block(rx);
    active = 0;
    if (coppa_link_process(a, tick * TICK_MS, rx, BLOCK, tx, BLOCK, &active) != COPPA_OK) {
      fprintf(stderr, "coppa_link_process failed: %s\n", coppa_last_error());
      return 1;
    }
    if (active > 0)
      keyed = 1;
    while ((rc = coppa_link_next_event(a, &ev)) == COPPA_OK) {
      events++;
      printf("event at %llu ms (dial + %llu): kind=%d reason=%d remote=%s\n",
             (unsigned long long)(tick * TICK_MS),
             (unsigned long long)(tick * TICK_MS - dial_ms), (int)ev.kind, (int)ev.reason,
             ev.remote);
      if (!check("DISCONNECTED from N0BBB with reason 6",
                 ev.kind == COPPA_LINK_EVENT_DISCONNECTED &&
                     ev.reason == COPPA_LINK_REASON_CHANNEL_BUSY && strcmp(ev.remote, "N0BBB") == 0))
        return 1;
      if (!check("not before the bound", tick * TICK_MS >= dial_ms + BUSY_WAIT_MS))
        return 1;
    }
    if (rc != COPPA_NONE_PENDING) {
      fprintf(stderr, "coppa_link_next_event failed: %s\n", coppa_last_error());
      return 1;
    }
  }
  if (!check("exactly one event", events == 1))
    return 1;
  if (!check("no CONNECT request keyed", !keyed))
    return 1;
  if (!check("state is IDLE", coppa_link_state(a) == COPPA_LINK_STATE_IDLE))
    return 1;

  /* Nothing keys and no further event arrives after the call ended. */
  for (end = tick + 100; tick < end; tick++) {
    frame_block(rx);
    active = 0;
    if (coppa_link_process(a, tick * TICK_MS, rx, BLOCK, tx, BLOCK, &active) != COPPA_OK)
      return 1;
    if (active > 0)
      keyed = 1;
  }
  if (!check("still silent", !keyed))
    return 1;
  if (!check_rc("no later event", coppa_link_next_event(a, &ev), COPPA_NONE_PENDING, NULL))
    return 1;

  coppa_link_destroy(&a);
  printf("all %d checks passed\n", passed);
  return 0;
}
