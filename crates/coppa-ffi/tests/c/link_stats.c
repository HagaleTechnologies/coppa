/*
 * COP-308: a C host reads a link's signal report with coppa_link_stats.
 *
 * Checks the struct size, the null-link, null-out and short struct_size
 * errors with their coppa_last_error() text, and the idle report (nothing
 * heard). Then connects N0AAA to N0BBB over an in-memory audio cable and
 * checks N0AAA's report: a decoded frame at speed level 1 with a clean SNR
 * and an offset within 1 Hz, and no retransmitted or failed frames.
 * COP-307: test_tx_speed_api builds a link through coppa_link_new_v2 with
 * adaptation on, reads its TX level with coppa_link_tx_speed_level, and
 * checks the null, short-size and bad-flag errors.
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
#define MAX_TICKS 6000 /* 120 s of virtual time */

static int passed = 0;

/* Check a return code and, when expect is not NULL, the last error text. */
static int check_rc(const char *label, int32_t rc, int32_t want, const char *expect) {
  const char *err = coppa_last_error();
  printf("%s: rc=%d err=%s\n", label, (int)rc, err ? err : "(no error)");
  if (rc != want) {
    fprintf(stderr, "FAIL: %s returned %d, expected %d\n", label, (int)rc, (int)want);
    return 0;
  }
  if (expect != NULL && (err == NULL || strstr(err, expect) == NULL)) {
    fprintf(stderr, "FAIL: %s: expected error containing %s\n", label, expect);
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

static void init_stats(coppa_link_stats_t *s) {
  memset(s, 0, sizeof *s);
  s->struct_size = (uint32_t)sizeof *s;
}

/* COP-307 (ABI 1.4): the versioned config and the TX level query. */
static int test_tx_speed_api(void) {
  coppa_link_config_v2_t cfg;
  coppa_link_t *link;
  int32_t level;
  if (!check("ABI is 1.4 or later within major 1",
             (coppa_abi_version() >> 16) == 1u && (coppa_abi_version() & 0xffffu) >= 4u))
    return 0;
  if (!check("coppa_link_new_v2(NULL) is NULL", coppa_link_new_v2(NULL) == NULL))
    return 0;
  if (!check_rc("coppa_link_tx_speed_level(NULL)", coppa_link_tx_speed_level(NULL),
                COPPA_ERR_NULL_ARG, "coppa_link_tx_speed_level"))
    return 0;
  memset(&cfg, 0, sizeof cfg);
  cfg.base.struct_size = (uint32_t)sizeof cfg.base;
  cfg.base.callsign = "N1LIB";
  if (!check("short struct_size is refused", coppa_link_new_v2(&cfg) == NULL))
    return 0;
  cfg.base.struct_size = (uint32_t)sizeof cfg;
  cfg.adaptive_speed_level = 2;
  if (!check("flag 2 is refused", coppa_link_new_v2(&cfg) == NULL))
    return 0;
  cfg.base.speed_level = 2;
  cfg.adaptive_speed_level = 1;
  link = coppa_link_new_v2(&cfg);
  if (!check("coppa_link_new_v2 with adaptation on", link != NULL))
    return 0;
  level = coppa_link_tx_speed_level(link);
  coppa_link_destroy(&link);
  return check("idle TX level is the configured level", level == 2);
}

int main(void) {
  static float a_out[BLOCK], b_out[BLOCK], a_next[BLOCK], b_next[BLOCK];
  coppa_link_stats_t s;
  coppa_link_event_t ev;
  int a_conn = 0;
  uint64_t tick;
  coppa_link_t *a;
  coppa_link_t *b;

  if (!check("sizeof(coppa_link_stats_t) == 32", sizeof(coppa_link_stats_t) == 32))
    return 1;
  if (!test_tx_speed_api())
    return 1;

  a = make_link("N0AAA");
  b = make_link("N0BBB");
  if (a == NULL || b == NULL)
    return 1;

  init_stats(&s);
  if (!check_rc("coppa_link_stats(NULL link)", coppa_link_stats(NULL, &s), COPPA_ERR_NULL_ARG,
                "coppa_link_stats: link is null"))
    return 1;
  if (!check_rc("coppa_link_stats(NULL out)", coppa_link_stats(a, NULL), COPPA_ERR_NULL_ARG,
                "coppa_link_stats: out is null"))
    return 1;
  init_stats(&s);
  s.struct_size = 0;
  if (!check_rc("coppa_link_stats(struct_size=0)", coppa_link_stats(a, &s),
                COPPA_ERR_INVALID_PARAM,
                "struct_size 0 is smaller than this library's coppa_link_stats_t (32 bytes)"))
    return 1;

  init_stats(&s);
  if (!check_rc("coppa_link_stats(idle)", coppa_link_stats(a, &s), COPPA_OK, NULL))
    return 1;
  printf("idle: heard=%u snr=%.2f retx=%llu failed=%llu\n", (unsigned)s.heard, (double)s.snr_db,
         (unsigned long long)s.frames_retransmitted, (unsigned long long)s.frames_failed);
  if (!check("idle report says nothing heard",
             s.heard == 0 && s.speed_level == 0 && s.frames_retransmitted == 0 &&
                 s.frames_failed == 0))
    return 1;

  if (coppa_link_listen(b, true) != COPPA_OK || coppa_link_connect(a, "N0BBB", 0) != COPPA_OK) {
    fprintf(stderr, "listen/connect failed: %s\n", coppa_last_error());
    return 1;
  }
  for (tick = 0; tick < MAX_TICKS && !a_conn; tick++) {
    uint64_t now = tick * TICK_MS;
    if (coppa_link_process(a, now, b_out, BLOCK, a_next, BLOCK, NULL) != COPPA_OK ||
        coppa_link_process(b, now, a_out, BLOCK, b_next, BLOCK, NULL) != COPPA_OK) {
      fprintf(stderr, "coppa_link_process failed: %s\n", coppa_last_error());
      return 1;
    }
    memcpy(a_out, a_next, sizeof a_out);
    memcpy(b_out, b_next, sizeof b_out);
    while (coppa_link_next_event(a, &ev) == COPPA_OK) {
      if (ev.kind == COPPA_LINK_EVENT_CONNECTED)
        a_conn = 1;
    }
  }
  if (!check("N0AAA connected", a_conn))
    return 1;

  init_stats(&s);
  if (!check_rc("coppa_link_stats(connected)", coppa_link_stats(a, &s), COPPA_OK, NULL))
    return 1;
  printf("connected (tick %u): heard=%u level=%u snr=%.2f cfo=%.3f retx=%llu failed=%llu\n",
         (unsigned)tick, (unsigned)s.heard, (unsigned)s.speed_level, (double)s.snr_db,
         (double)s.cfo_hz, (unsigned long long)s.frames_retransmitted,
         (unsigned long long)s.frames_failed);
  /* The offset is compared without fabs so the program needs no -lm. */
  if (!check("connected report describes a clean frame",
             s.heard == 1 && s.speed_level == 1 && s.snr_db > 15.0f && s.cfo_hz > -1.0f &&
                 s.cfo_hz < 1.0f && s.frames_retransmitted == 0 && s.frames_failed == 0))
    return 1;

  coppa_link_destroy(&a);
  coppa_link_destroy(&b);
  printf("all %d checks passed\n", passed);
  return 0;
}
