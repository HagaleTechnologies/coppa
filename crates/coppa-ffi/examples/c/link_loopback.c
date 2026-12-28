/*
 * COP-139: two coppa links in one process over an in-memory audio cable.
 *
 * Each tick is 20 ms: both links get the other's previous 960-sample block
 * (48 kHz mono) and produce their next one. A real program calls
 * coppa_link_process from its audio callback instead and keys the
 * transmitter while tx_active > 0.
 *
 * With no argument, N0BBB listens, N0AAA connects, sends 23 bytes and
 * disconnects. It exits 0 only if the bytes arrive intact and all four
 * events are seen.
 *
 * With "restart" (COP-272), N0AAA connects to the listening N0BBB, and 35 s
 * after N0BBB reports connected N0AAA's app "restarts": the link is destroyed
 * without disconnecting, created again and dials N0BBB. N0BBB reports the old
 * session's end (COPPA_LINK_REASON_REMOTE) and then the new connection, and
 * the new N0AAA sends 200 bytes. It exits 0 only if both links report exactly
 * those events in that order and the bytes arrive intact. Any other argument
 * prints a usage line and exits 2.
 *
 * Builds as C11 and as C++17 with -Wall -Wextra -Wpedantic -Werror; CI runs
 * both, in both forms (.github/workflows/ci.yml).
 */
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "coppa.h"

#define BLOCK 960
#define TICK_MS 20
#define MAX_TICKS 6000 /* 120 s of virtual time, for each run */
#define RESTART_AFTER_MS 35000 /* restart this long after N0BBB connects */
#define RESTART_LEN 200

static const char *reason_name(int32_t reason) {
  switch (reason) {
  case COPPA_LINK_REASON_LOCAL:
    return "local";
  case COPPA_LINK_REASON_REMOTE:
    return "remote";
  case COPPA_LINK_REASON_TIMEOUT:
    return "timeout";
  case COPPA_LINK_REASON_RETRIES_EXHAUSTED:
    return "retries exhausted";
  case COPPA_LINK_REASON_HANDSHAKE_FAILED:
    return "handshake failed";
  default:
    return "none";
  }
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

/* Print and count the link's pending events. */
static void drain_events(coppa_link_t *link, const char *self, int *connected,
                         int *disconnected) {
  coppa_link_event_t ev;
  while (coppa_link_next_event(link, &ev) == COPPA_OK) {
    if (ev.kind == COPPA_LINK_EVENT_CONNECTED) {
      printf("%s connected to %s\n", self, ev.remote);
      *connected = 1;
    } else if (ev.kind == COPPA_LINK_EVENT_DISCONNECTED) {
      printf("%s disconnected (%s)\n", self, reason_name(ev.reason));
      *disconnected = 1;
    }
  }
}

static int run_basic(void) {
  static float a_out[BLOCK], b_out[BLOCK], a_next[BLOCK], b_next[BLOCK];
  static const char msg[] = "hello over a coppa link";
  const uintptr_t msg_len = sizeof msg - 1;
  uint8_t got[64];
  uintptr_t got_len = 0;
  int a_conn = 0, b_conn = 0, a_disc = 0, b_disc = 0, sent = 0, closing = 0;
  uint64_t tick;
  coppa_link_t *a = make_link("N0AAA");
  coppa_link_t *b = make_link("N0BBB");
  if (a == NULL || b == NULL)
    return 1;

  if (coppa_link_listen(b, true) != COPPA_OK || coppa_link_connect(a, "N0BBB", 0) != COPPA_OK) {
    fprintf(stderr, "listen/connect failed: %s\n", coppa_last_error());
    return 1;
  }

  for (tick = 0; tick < MAX_TICKS && !(a_disc && b_disc); tick++) {
    uint64_t now = tick * TICK_MS;
    uintptr_t n = 0;
    if (coppa_link_process(a, now, b_out, BLOCK, a_next, BLOCK, NULL) != COPPA_OK ||
        coppa_link_process(b, now, a_out, BLOCK, b_next, BLOCK, NULL) != COPPA_OK) {
      fprintf(stderr, "coppa_link_process failed: %s\n", coppa_last_error());
      return 1;
    }
    memcpy(a_out, a_next, sizeof a_out);
    memcpy(b_out, b_next, sizeof b_out);

    drain_events(a, "N0AAA", &a_conn, &a_disc);
    drain_events(b, "N0BBB", &b_conn, &b_disc);

    if (a_conn && b_conn && !sent) {
      if (coppa_link_send(a, (const uint8_t *)msg, msg_len) != COPPA_OK) {
        fprintf(stderr, "coppa_link_send failed: %s\n", coppa_last_error());
        return 1;
      }
      sent = 1;
    }

    if (coppa_link_recv(b, got + got_len, sizeof got - got_len, &n) != COPPA_OK)
      return 1;
    if (n > 0) {
      got_len += n;
      if (got_len == msg_len)
        printf("N0BBB received %u bytes: %.*s\n", (unsigned)got_len, (int)got_len,
               (const char *)got);
    }

    if (sent && !closing && got_len == msg_len) {
      uintptr_t pending = 1;
      if (coppa_link_pending(a, &pending) == COPPA_OK && pending == 0) {
        if (coppa_link_disconnect(a, now) != COPPA_OK) {
          fprintf(stderr, "coppa_link_disconnect failed: %s\n", coppa_last_error());
          return 1;
        }
        closing = 1;
      }
    }
  }

  coppa_link_destroy(&a);
  coppa_link_destroy(&b);

  if (got_len != msg_len || memcmp(got, msg, msg_len) != 0) {
    fprintf(stderr, "FAIL: N0BBB received %u of %u bytes\n", (unsigned)got_len,
            (unsigned)msg_len);
    return 1;
  }
  if (!(a_conn && b_conn && a_disc && b_disc)) {
    fprintf(stderr, "FAIL: missing events after %u ticks\n", (unsigned)tick);
    return 1;
  }
  return 0;
}

/* Print one event as drain_events does. */
static void print_event(const char *self, const coppa_link_event_t *ev) {
  if (ev->kind == COPPA_LINK_EVENT_CONNECTED)
    printf("%s connected to %s\n", self, ev->remote);
  else if (ev->kind == COPPA_LINK_EVENT_DISCONNECTED)
    printf("%s disconnected (%s)\n", self, reason_name(ev->reason));
}

/* Print the caller's pending events. Each caller link must report exactly one
   event, connected to N0BBB; *step counts it. Returns 0, or 1 on any other
   event. */
static int drain_caller(coppa_link_t *a, int *step) {
  coppa_link_event_t ev;
  while (coppa_link_next_event(a, &ev) == COPPA_OK) {
    print_event("N0AAA", &ev);
    if (*step != 0 || ev.kind != COPPA_LINK_EVENT_CONNECTED || strcmp(ev.remote, "N0BBB") != 0) {
      fprintf(stderr, "FAIL: unexpected N0AAA event (kind %d, reason %s)\n", (int)ev.kind,
              reason_name(ev.reason));
      return 1;
    }
    *step = 1;
  }
  return 0;
}

/* Print the listener's pending events and check their order: connected, then
   (only after the restart) disconnected (remote), then connected, all with
   N0AAA. *step counts the events seen; *connected_ms records when the first
   one arrived. Returns 0, or 1 on any other event. */
static int drain_listener(coppa_link_t *b, int restarted, uint64_t now, int *step,
                          uint64_t *connected_ms) {
  static const int32_t kinds[3] = {COPPA_LINK_EVENT_CONNECTED, COPPA_LINK_EVENT_DISCONNECTED,
                                   COPPA_LINK_EVENT_CONNECTED};
  static const int32_t reasons[3] = {COPPA_LINK_REASON_NONE, COPPA_LINK_REASON_REMOTE,
                                     COPPA_LINK_REASON_NONE};
  coppa_link_event_t ev;
  while (coppa_link_next_event(b, &ev) == COPPA_OK) {
    print_event("N0BBB", &ev);
    if (*step >= 3 || (*step > 0 && !restarted) || ev.kind != kinds[*step] ||
        ev.reason != reasons[*step] || strcmp(ev.remote, "N0AAA") != 0) {
      fprintf(stderr, "FAIL: unexpected N0BBB event (kind %d, reason %s)\n", (int)ev.kind,
              reason_name(ev.reason));
      return 1;
    }
    if (*step == 0)
      *connected_ms = now;
    (*step)++;
  }
  return 0;
}

/* The restart run's ticks. *ap is the caller; it is destroyed and created
   again 35 s after the listener connects. Returns the exit code. */
static int restart_ticks(coppa_link_t **ap, coppa_link_t *b) {
  static float a_out[BLOCK], b_out[BLOCK], a_next[BLOCK], b_next[BLOCK];
  uint8_t want[RESTART_LEN], got[RESTART_LEN];
  uintptr_t got_len = 0;
  int a_step = 0, b_step = 0, restarted = 0, sent = 0, i;
  uint64_t tick, b_connected_ms = 0;

  for (i = 0; i < RESTART_LEN; i++)
    want[i] = (uint8_t)((i * 37 + 11) % 256);

  if (coppa_link_listen(b, true) != COPPA_OK || coppa_link_connect(*ap, "N0BBB", 0) != COPPA_OK) {
    fprintf(stderr, "listen/connect failed: %s\n", coppa_last_error());
    return 1;
  }

  for (tick = 0; tick < MAX_TICKS && got_len < RESTART_LEN; tick++) {
    uint64_t now = tick * TICK_MS;
    uintptr_t n = 0;
    if (coppa_link_process(*ap, now, b_out, BLOCK, a_next, BLOCK, NULL) != COPPA_OK ||
        coppa_link_process(b, now, a_out, BLOCK, b_next, BLOCK, NULL) != COPPA_OK) {
      fprintf(stderr, "coppa_link_process failed: %s\n", coppa_last_error());
      return 1;
    }
    memcpy(a_out, a_next, sizeof a_out);
    memcpy(b_out, b_next, sizeof b_out);

    if (drain_caller(*ap, &a_step) != 0 ||
        drain_listener(b, restarted, now, &b_step, &b_connected_ms) != 0)
      return 1;

    if (!restarted && a_step == 1 && b_step == 1 && now - b_connected_ms >= RESTART_AFTER_MS) {
      /* The app is killed: no coppa_link_disconnect, so nothing is keyed. */
      coppa_link_destroy(ap);
      printf("N0AAA restarted without disconnecting\n");
      *ap = make_link("N0AAA");
      if (*ap == NULL)
        return 1;
      /* The old caller's last block must not reach the listener. */
      memset(a_out, 0, sizeof a_out);
      if (coppa_link_connect(*ap, "N0BBB", now) != COPPA_OK) {
        fprintf(stderr, "coppa_link_connect failed: %s\n", coppa_last_error());
        return 1;
      }
      restarted = 1;
      a_step = 0;
    }

    if (restarted && a_step == 1 && !sent) {
      if (coppa_link_send(*ap, want, RESTART_LEN) != COPPA_OK) {
        fprintf(stderr, "coppa_link_send failed: %s\n", coppa_last_error());
        return 1;
      }
      sent = 1;
    }

    if (coppa_link_recv(b, got + got_len, sizeof got - got_len, &n) != COPPA_OK)
      return 1;
    got_len += n;
  }

  if (got_len != RESTART_LEN || memcmp(got, want, RESTART_LEN) != 0) {
    fprintf(stderr, "FAIL: N0BBB received %u of %u bytes after %u ticks\n", (unsigned)got_len,
            (unsigned)RESTART_LEN, (unsigned)tick);
    return 1;
  }
  if (!(restarted && a_step == 1 && b_step == 3)) {
    fprintf(stderr, "FAIL: missing events after %u ticks\n", (unsigned)tick);
    return 1;
  }
  printf("N0BBB received %u bytes after the restart\n", (unsigned)got_len);
  return 0;
}

static int run_restart(void) {
  coppa_link_t *a = make_link("N0AAA");
  coppa_link_t *b = make_link("N0BBB");
  int rc = 1;
  if (a != NULL && b != NULL)
    rc = restart_ticks(&a, b);
  coppa_link_destroy(&a);
  coppa_link_destroy(&b);
  return rc;
}

int main(int argc, char **argv) {
  if (argc < 2)
    return run_basic();
  if (argc == 2 && strcmp(argv[1], "restart") == 0)
    return run_restart();
  fprintf(stderr, "usage: link_loopback [restart]\n");
  return 2;
}
