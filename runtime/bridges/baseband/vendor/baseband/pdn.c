// SPDX-License-Identifier: MIT
// The session owns the worker. Only that worker touches the WDS handle, the
// transport and the network snapshot. A change of epoch cancels every phase
// (including an already-established call) before a new owner can use mux 8.
#include "pdn.h"
#include "pdn_net.h"
#include "../qmi/qmux_proxy.h"

#include <arpa/inet.h>
#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/eventfd.h>
#include <time.h>
#include <unistd.h>

enum { PDN_MUX_ID = QMUX_DATA_MUX_BASE + 1, APN_SIZE = 101, RELEASE_WAIT_S = 3600 };

// Seconds. The tests shorten them.
#ifndef PDN_RETRIES
// Before each new try, as Android spaces its own. After a start of iOS or a dead zone the network is back within
// seconds, and a lasting refusal must not keep the modem busy. The last one repeats: nobody else would ask again.
#define PDN_RETRIES 3, 5, 10, 20, 40, 60, 120, 240, 600
#define PDN_RECONNECT 2 // after a call that had lasted PDN_STABLE
#define PDN_STABLE 60
#define PDN_CHECK 300   // ask about a quiet live call, in case the modem's indication was lost
#define PDN_ASK 15      // ask again when the modem did not say whether the call is there
#endif

struct attach {
    int sub;
    bool mapped, sole;
    char apn[APN_SIZE];
};

// How One UI calls on its data SIM.
struct line {
    char apn[APN_SIZE];
    qmi_wds_login login;
};

struct br_pdn {
    pthread_mutex_t mu;
    pthread_cond_t changed;
    pthread_t worker;
    struct br_pdn_net guest_net;
    char *scratch;
    char fallback_apn[APN_SIZE];
    unsigned slot, line_slot;
    struct line line;
    struct attach by_slot[2];
    bool radio, enabled, guest, stopping, busy, release_failed, release_pending, slot_map_verified;
    bool guest_reported;
    bool line_up; // the live call runs on One UI's APN
    int active_sub;
    unsigned active_slot;
    uint64_t epoch;
    int wake; // eventfd: the epoch changed, for the poll on a live call
};

// Only the attach APN TLV, never a printable substring of another field.
// Accept plain and length-prefixed network names, including single labels.
static bool apn_bytes_valid(const uint8_t *v, size_t n) {
    if (!v || !n || n >= APN_SIZE) return false;
    size_t label = 0;
    for (size_t i = 0; i < n; ++i) {
        uint8_t c = v[i];
        if (c == '.') {
            if (!label || v[i - 1] == '-') return false;
            label = 0;
            continue;
        }
        bool alnum = (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9');
        if ((!alnum && !(c == '-' && label)) || ++label > 63) return false;
    }
    return label && v[n - 1] != '-';
}

static bool parse_apn(const uint8_t *v, size_t n, char out[APN_SIZE]) {
    if (!out) return false;
    if (!apn_bytes_valid(v, n)) {
        if (!v || !n || v[0] != n - 1 || !apn_bytes_valid(v + 1, n - 1)) return false;
        ++v;
        --n;
    }
    memcpy(out, v, n);
    out[n] = 0;
    return true;
}

// Called with mu held. The slot of mobile data, or 0: the selected one, else One UI's, else the only card. A slot
// counts only while its card is ready. Do not infer a choice from which proxy spoke first.
static unsigned chosen(const br_pdn *p) {
    unsigned slot = p->slot ? p->slot : p->line_slot;
    if (slot && p->by_slot[slot - 1].mapped) return slot;
    for (unsigned i = 0; !p->slot && i < 2; i++)
        if (p->by_slot[i].mapped && p->by_slot[i].sole) return i + 1;
    return 0;
}

// Called with mu held.
static const struct attach *wanted(const br_pdn *p) {
    if (!p->enabled || !p->radio || !p->slot_map_verified || p->stopping || p->guest || p->release_failed) return NULL;
    unsigned slot = chosen(p);
    return slot ? &p->by_slot[slot - 1] : NULL;
}

static void advance(br_pdn *p) {
    p->epoch++;
    pthread_cond_broadcast(&p->changed);
    (void)eventfd_write(p->wake, 1);
}

// Wait for cancellation, optionally with a monotonic deadline. Zero only
// checks ownership. No radio command is issued while the mutex is held.
static bool cancelled(br_pdn *p, uint64_t epoch, int seconds) {
    struct timespec until;
    if (seconds > 0) {
        clock_gettime(CLOCK_MONOTONIC, &until);
        until.tv_sec += seconds;
    }
    pthread_mutex_lock(&p->mu);
    while (seconds && p->epoch == epoch) {
        int rc = seconds < 0 ? pthread_cond_wait(&p->changed, &p->mu)
                             : pthread_cond_timedwait(&p->changed, &p->mu, &until);
        if (rc) break;
    }
    bool stop = p->epoch != epoch;
    pthread_mutex_unlock(&p->mu);
    return stop;
}

static bool usable_ip(const qmi_wds_settings *s) {
    struct in_addr ip;
    return s->have_ipv4 && inet_pton(AF_INET, s->ipv4, &ip) == 1 && ip.s_addr && ip.s_addr != INADDR_NONE;
}

static bool remember_queried_apn(br_pdn *p, uint64_t epoch, int sub, const char *apn) {
    pthread_mutex_lock(&p->mu);
    bool current = p->epoch == epoch && p->busy && p->active_sub == sub &&
                   p->active_slot >= 1 && p->active_slot <= 2;
    if (current) {
        struct attach *stored = &p->by_slot[p->active_slot - 1];
        current = stored->mapped && stored->sub == sub &&
                  (!stored->apn[0] || !strcmp(stored->apn, apn));
        if (current && !stored->apn[0]) memcpy(stored->apn, apn, strlen(apn) + 1);
    }
    pthread_mutex_unlock(&p->mu);
    return current;
}

static void set_release_pending(br_pdn *p, bool on) {
    pthread_mutex_lock(&p->mu);
    p->release_pending = on;
    pthread_cond_broadcast(&p->changed);
    pthread_mutex_unlock(&p->mu);
}

// During a 2G call the network suspends packet data and the modem answers StopNetwork only when the call is
// over (the S23 Ultra, 2026-12-30). Mux 8 stays ours until then; nothing is sent again. True: released.
static bool late_release(br_pdn *p, qmi_client *c, uint16_t *err) {
    fprintf(stderr, "pdn: StopNetwork not answered yet, waiting (a voice call suspends data)\n");
    set_release_pending(p, true);
    int rc = -ETIMEDOUT;
    for (unsigned s = 0; rc == -ETIMEDOUT && s < RELEASE_WAIT_S; ++s) {
        pthread_mutex_lock(&p->mu);
        bool stop = p->stopping;
        pthread_mutex_unlock(&p->mu);
        if (stop) break;
        rc = qmi_wds_stop_network_late(c, 1000, err);
    }
    set_release_pending(p, false);
    return !rc;
}

// StartNetwork with One UI's APN, which carries the phone's internet already, else with the one of the LTE attach
// (on some networks that one serves calls only, and 5G has none), else with the configured one. 0 once the modem
// has started the call; *step names what failed.
static int start_call(br_pdn *p, uint64_t epoch, qmi_client *c, const struct attach *a, const struct line *line,
                      qmi_wds_started *handle, uint16_t *err, const char **step) {
    static const char *const from[] = { "One UI's APN", "the attach APN", "native-cellular-apn" };
    char queried[APN_SIZE];
    const char *tried[3] = {0};
    int rc = -ENOENT;
    for (unsigned i = 0; i < 3; ++i) {
        const char *apn = i == 0 ? line->apn : i == 1 ? a->apn : p->fallback_apn;
        if (i == 1 && !apn[0]) {
            uint16_t query_error = 0;
            *step = "GetLTEAttachParameters";
            if (cancelled(p, epoch, 0)) return -ECANCELED;
            int query_rc = qmi_wds_get_lte_attach_apn(c, queried, sizeof queried, &query_error);
            if (query_rc) {
                fprintf(stderr, "pdn: GetLTEAttachParameters rc=%d qmi=0x%04x\n", query_rc, query_error);
                if (!tried[0]) { rc = query_rc; *err = query_error; }
                continue;
            }
            if (!remember_queried_apn(p, epoch, a->sub, queried)) return -ECANCELED;
            apn = queried;
        }
        if (!apn[0] || (tried[0] && !strcasecmp(apn, tried[0])) || (tried[1] && !strcasecmp(apn, tried[1]))) continue;
        tried[i] = apn;
        *step = "StartNetwork";
        if (cancelled(p, epoch, 0)) return -ECANCELED;
        rc = qmi_wds_start_network(c, 0, apn, i == 0 ? &line->login : NULL, 0, handle, err);
        if (!rc) {
            pthread_mutex_lock(&p->mu);
            p->line_up = i == 0;
            pthread_mutex_unlock(&p->mu);
            return 0;
        }
        fprintf(stderr, "pdn: StartNetwork with %s failed (QMI 0x%04x, reason %u/%d)\n", from[i], *err,
                handle->verbose_type, handle->verbose_reason);
        // Without an answer that call may still start. Nothing else goes out on this client: closing it ends the call.
        if (rc != -EREMOTEIO) return rc;
    }
    return rc;
}

static int retry_delay(unsigned failures) {
    static const uint16_t delays[] = { PDN_RETRIES };
    const unsigned n = sizeof delays / sizeof *delays;
    return delays[failures < n ? failures - 1 : n - 1];
}

static int64_t seconds_now(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return now.tv_sec;
}

// The modem restarted under this client: its call ended, and nothing sent to it is answered.
static bool modem_gone(int rc) {
    return rc == -ENODEV || rc == -ECONNRESET || rc == -EHOSTUNREACH || rc == -ENETRESET || rc == -ENOTCONN ||
           rc == -ENETUNREACH || rc == -ECONNREFUSED;
}

static void on_status(void *ctx, unsigned service, const qmi_msg *m) {
    qmi_wds_status_ind s;
    (void)service;
    if (!qmi_wds_decode_status_ind(m, &s) && (s.status == 1 || s.reconfiguration)) *(bool *)ctx = true;
}

enum call_end { CALL_CANCELLED, CALL_DROPPED, CALL_MOVED };

// Waits on a live call. The network can end it (no coverage, an operator's time limit) or give it another address, the
// modem can restart, and nobody else tells this worker. An indication is a hint only: the modem's own answer decides.
static enum call_end watch_call(br_pdn *p, uint64_t epoch, qmi_client *c, bool *hint, const char *ip) {
    struct pollfd fds[] = { { .fd = p->wake, .events = POLLIN }, { .fd = qmi_client_fd(c), .events = POLLIN } };
    for (unsigned silent = 0;;) {
        eventfd_t ignored;
        (void)eventfd_read(p->wake, &ignored);
        if (cancelled(p, epoch, 0)) return CALL_CANCELLED;
        // What the modem said during the last question is asked about at once.
        int ready = *hint && !silent ? 0 : poll(fds, 2, (silent ? PDN_ASK : PDN_CHECK) * 1000);
        if (cancelled(p, epoch, 0)) return CALL_CANCELLED;
        if (ready > 0 && fds[1].revents & ~POLLIN) {
            fds[1].fd = -1; // a broken socket would end every poll at once
            *hint = true;
        }
        while (qmi_client_pump(c, 0) > 0) {}
        if (ready && !*hint) continue;
        bool told = *hint;
        *hint = false;
        uint16_t err = 0;
        int status = 0, rc = qmi_wds_get_packet_status(c, &status, &err);
        if (modem_gone(rc) || (!rc && status == 1)) return CALL_DROPPED;
        if (rc) {
            // No answer proves nothing at first. After a minute this client is of no use any more.
            if (++silent == 4) return CALL_DROPPED;
            *hint |= told;
            continue;
        }
        silent = 0;
        qmi_wds_settings now = {0};
        if (told && !qmi_wds_get_current_settings(c, &now, &err) && usable_ip(&now) && strcmp(now.ipv4, ip))
            return CALL_MOVED;
    }
}

static void host_call(br_pdn *p, uint64_t epoch, const struct attach *a, const struct line *line) {
    unsigned failures = 0;
    for (int delay = 0;; delay = failures ? retry_delay(failures) : PDN_RECONNECT) {
        if (cancelled(p, epoch, delay)) return;
        uint16_t err = 0;
        int rc = 0;
        qmi_transport *t = qmi_qrtr_open();
        // qmi_client_open consumes t even on failure.
        qmi_client *c = t ? qmi_client_open(t, QMI_SVC_WDS, 1000, &rc) : NULL;
        if (!c) {
            fprintf(stderr, "pdn: WDS unavailable (%d), attempt %u\n", t ? rc : -errno, ++failures);
            continue;
        }
        bool hint = false;
        qmi_client_on_indication(c, on_status, &hint);
        struct br_pdn_net net = {0};
        qmi_wds_started handle = {0};
        enum call_end end = CALL_CANCELLED;
        bool started = false, up = false, setup_failed = false, lasted = false;
        const char *step = "bind subscription";
        if (cancelled(p, epoch, 0) || qmi_bind_subscription(c, a->sub, &err)) goto release;
        step = "bind mux";
        if (cancelled(p, epoch, 0) || qmi_wds_bind_mux_data_port(c, 4, 1, PDN_MUX_ID, &err)) goto release;
        if (start_call(p, epoch, c, a, line, &handle, &err, &step)) goto release;
        started = true;
        step = "GetCurrentSettings";
        for (unsigned i = 0; i < 30; ++i) {
            qmi_wds_settings settings = {0};
            if (cancelled(p, epoch, i ? 2 : 0)) break;
            if (qmi_wds_get_current_settings(c, &settings, &err) || !usable_ip(&settings)) continue;
            if (cancelled(p, epoch, 0)) break;
            if (br_pdn_net_apply(&net, &settings, p->scratch)) {
                setup_failed = true;
                fprintf(stderr, "pdn: rmnet setup failed (%d)\n", errno);
                break;
            }
            up = true;
            fprintf(stderr, "pdn: PDN up on %s, subscription %d\n", PDN_NETDEV, a->sub);
            int64_t since = seconds_now();
            end = watch_call(p, epoch, c, &hint, settings.ipv4);
            lasted = seconds_now() - since >= PDN_STABLE;
            if (end != CALL_CANCELLED)
                fprintf(stderr, "pdn: %s after %lld s, calling again\n",
                        end == CALL_DROPPED ? "the network ended the call" : "the network changed the address",
                        (long long)(seconds_now() - since));
            break;
        }
    release:
        if (!up && !setup_failed && !cancelled(p, epoch, 0))
            fprintf(stderr, "pdn: %s failed (QMI 0x%04x), attempt %u\n", step, err, failures + 1);
        br_pdn_net_restore(&net);
        // Even cancellation between StartNetwork and GetCurrentSettings,
        // or a failed setup, must stop the exact handle on its owning client.
        int stop_rc = started && end != CALL_DROPPED ? qmi_wds_stop_network(c, handle.handle, &err) : 0;
        bool failed = stop_rc && !modem_gone(stop_rc) && (stop_rc != -ETIMEDOUT || !late_release(p, c, &err));
        qmi_client_close(c);
        if (failed) {
            fprintf(stderr, "pdn: StopNetwork failed (QMI 0x%04x), mux unavailable\n", err);
            pthread_mutex_lock(&p->mu);
            p->release_failed = true;
            pthread_mutex_unlock(&p->mu);
            return;
        }
        if (started) fprintf(stderr, "pdn: host bearer released\n");
        failures = lasted ? 0 : failures + 1;
    }
}

static void *pdn_thread(void *opaque) {
    br_pdn *p = opaque;
    pthread_mutex_lock(&p->mu);
    uint64_t done = 0, reported = UINT64_MAX;
    while (!p->stopping) {
        const struct attach *a = wanted(p);
        if (!a || done == p->epoch) {
            if (reported != p->epoch) {
                fprintf(stderr, "pdn: wait radio=%u enabled=%u slot=%u one-ui=%u sim1=%u sim2=%u apn1=%u apn2=%u guest=%u "
                        "release_failed=%u\n", p->radio, p->enabled, p->slot, p->line_slot, p->by_slot[0].mapped,
                        p->by_slot[1].mapped, p->by_slot[0].apn[0] != 0, p->by_slot[1].apn[0] != 0, p->guest,
                        p->release_failed);
                reported = p->epoch;
            }
            pthread_cond_wait(&p->changed, &p->mu);
            continue;
        }
        struct attach current = *a;
        done = p->epoch;
        p->busy = true;
        p->active_sub = a->sub;
        p->active_slot = (unsigned)(a - p->by_slot) + 1;
        struct line line = {0};
        if (p->active_slot == p->line_slot) line = p->line;
        pthread_mutex_unlock(&p->mu);
        host_call(p, done, &current, &line);
        pthread_mutex_lock(&p->mu);
        p->busy = p->line_up = false;
        p->active_sub = -1;
        p->active_slot = 0;
        pthread_cond_broadcast(&p->changed);
    }
    pthread_mutex_unlock(&p->mu);
    return NULL;
}

br_pdn *br_pdn_create_with_apn(const char *scratch, const char *fallback_apn, bool radio, bool enabled, unsigned slot) {
    if (!scratch || !*scratch || slot > 2) return NULL;
    if (fallback_apn && !apn_bytes_valid((const uint8_t *)fallback_apn, strlen(fallback_apn))) return NULL;
    br_pdn *p = calloc(1, sizeof *p);
    if (!p) return NULL;
    p->radio = radio;
    p->enabled = enabled;
    p->slot = slot;
    p->active_sub = -1;
    if (fallback_apn) memcpy(p->fallback_apn, fallback_apn, strlen(fallback_apn) + 1);
    p->scratch = strdup(scratch);
    p->wake = eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK);
    if (!p->scratch || p->wake < 0 || pthread_mutex_init(&p->mu, NULL)) goto fail;
    pthread_condattr_t attr;
    if (pthread_condattr_init(&attr)) goto mutex;
    int rc = pthread_condattr_setclock(&attr, CLOCK_MONOTONIC);
    if (!rc) rc = pthread_cond_init(&p->changed, &attr);
    pthread_condattr_destroy(&attr);
    if (rc) goto mutex;
    if (!pthread_create(&p->worker, NULL, pdn_thread, p)) return p;
    pthread_cond_destroy(&p->changed);
mutex:
    pthread_mutex_destroy(&p->mu);
fail:
    if (p->wake >= 0) close(p->wake);
    free(p->scratch);
    free(p);
    return NULL;
}

br_pdn *br_pdn_create(const char *scratch, bool radio, bool enabled, unsigned slot) {
    return br_pdn_create_with_apn(scratch, NULL, radio, enabled, slot);
}

void br_pdn_prefer(br_pdn *p, unsigned slot, const char *apn, unsigned auth, const char *user, const char *password) {
    if (!p || slot > 2) return;
    struct line line = {0};
    if (slot && apn && apn_bytes_valid((const uint8_t *)apn, strlen(apn))) {
        memcpy(line.apn, apn, strlen(apn));
        if (auth && auth <= 3 && user && password && strlen(user) < sizeof line.login.user &&
            strlen(password) < sizeof line.login.password) {
            line.login.auth = (uint8_t)auth;
            memcpy(line.login.user, user, strlen(user));
            memcpy(line.login.password, password, strlen(password));
        }
    }
    pthread_mutex_lock(&p->mu);
    p->line_slot = slot;
    p->line = line;
    advance(p);
    pthread_mutex_unlock(&p->mu);
}

void br_pdn_update_slot_map(br_pdn *p, unsigned primary_slot, unsigned secondary_slot, bool sole) {
    if (!p) return;
    pthread_mutex_lock(&p->mu);
    unsigned map[2] = { primary_slot, secondary_slot };
    bool valid = primary_slot <= 2 && secondary_slot <= 2 &&
                 (!primary_slot || !secondary_slot || primary_slot != secondary_slot);
    struct attach next[2] = {0};
    if (valid) {
        for (unsigned sub = 0; sub < 2; ++sub) {
            unsigned slot = map[sub];
            if (!slot) continue;
            next[slot - 1].sub = (int)sub;
            next[slot - 1].mapped = true;
            next[slot - 1].sole = sole && (!!primary_slot != !!secondary_slot);
            const struct attach *old = &p->by_slot[slot - 1];
            if (old->mapped && old->sub == (int)sub)
                memcpy(next[slot - 1].apn, old->apn, sizeof next[slot - 1].apn);
        }
    }
    bool changed = !p->slot_map_verified;
    for (unsigned i = 0; i < 2; ++i)
        if (next[i].sub != p->by_slot[i].sub || next[i].mapped != p->by_slot[i].mapped ||
            next[i].sole != p->by_slot[i].sole || strcmp(next[i].apn, p->by_slot[i].apn)) {
            changed = true;
            break;
        }
    if (changed) {
        memcpy(p->by_slot, next, sizeof next);
        advance(p);
    }
    p->slot_map_verified = true;
    pthread_mutex_unlock(&p->mu);
}

void br_pdn_invalidate_attach(br_pdn *p, int sub, unsigned slot) {
    if (!p || sub < 0 || sub > 1 || !slot || slot > 2) return;
    pthread_mutex_lock(&p->mu);
    struct attach *a = &p->by_slot[slot - 1];
    if (a->mapped && a->sub == sub) {
        bool had_apn = a->apn[0] != 0;
        bool selected = chosen(p) == slot;
        bool active = p->busy && p->active_sub == sub && p->active_slot == slot;
        a->apn[0] = 0;
        if (active || (had_apn && selected)) advance(p);
    }
    pthread_mutex_unlock(&p->mu);
}

bool br_pdn_note_attach(br_pdn *p, int sub, unsigned slot, bool sole, const uint8_t *v, size_t n) {
    struct attach a = { .sub = sub, .mapped = true };
    if (!p || sub < 0 || sub > 1 || !slot || slot > 2 || !parse_apn(v, n, a.apn)) return false;
    pthread_mutex_lock(&p->mu);
    struct attach *old = &p->by_slot[slot - 1];
    a.sole = old->mapped && old->sub == sub && old->sole && sole;
    if (!p->radio || !p->slot_map_verified || p->guest || p->stopping || !old->mapped || old->sub != sub ||
        (old->sole == a.sole && !strcmp(old->apn, a.apn))) {
        pthread_mutex_unlock(&p->mu);
        return false;
    }
    const struct attach *previous = wanted(p);
    *old = a;
    // A live call on One UI's APN does not need the attach APN.
    if (previous != wanted(p) || (previous == old && !p->line_up)) advance(p);
    pthread_mutex_unlock(&p->mu);
    return true;
}

void br_pdn_configure(br_pdn *p, bool radio, bool enabled, unsigned slot) {
    if (!p || slot > 2) return;
    pthread_mutex_lock(&p->mu);
    if (p->radio != radio || p->enabled != enabled || p->slot != slot) {
        if (!radio) {
            for (unsigned i = 0; i < 2; ++i) p->by_slot[i].apn[0] = 0;
            p->slot_map_verified = false;
        }
        if (!radio || !enabled || slot != p->slot) br_pdn_net_restore(&p->guest_net);
        p->radio = radio;
        p->enabled = enabled;
        p->slot = slot;
        advance(p);
    }
    pthread_mutex_unlock(&p->mu);
}

bool br_pdn_guest_start(br_pdn *p) {
    if (!p) return true;
    pthread_mutex_lock(&p->mu);
    // iOS's apps use the phone's own sockets, and only the host's call puts an address and a route on rmnet_data7 for
    // them: with a call of iOS in its place they have no internet. So the host keeps mux 8 while it has a SIM to call
    // on, also between two tries, and until it has read the cards.
    bool taken = !p->guest;
    if (taken) {
        bool ours = wanted(p) != NULL;
        if (ours && !p->guest_reported) {
            p->guest_reported = true;
            fprintf(stderr, "pdn: iOS asked for a data call of its own, the host keeps the bearer\n");
        }
        if (ours || !p->radio || !p->enabled || !p->slot_map_verified || p->release_pending) {
            pthread_mutex_unlock(&p->mu);
            return false;
        }
        p->guest = true;
        advance(p);
    }
    // The caller holds the proxy lock, so a release that waits for the end of a call must not block it:
    // hanging up goes through the same proxy. The guest is refused and the host keeps the data session.
    while (p->busy && !p->release_pending) pthread_cond_wait(&p->changed, &p->mu);
    if (p->busy) {
        if (taken) { p->guest = false; advance(p); }
        pthread_mutex_unlock(&p->mu);
        return false;
    }
    bool ok = p->guest && p->radio && p->enabled && !p->release_failed && !p->stopping;
    pthread_mutex_unlock(&p->mu);
    return ok;
}

// Only a successful guest StartNetwork on mux 8 needs the guest link.
// Never raise arbitrary rmnet interfaces in response to an IP packet.
void br_pdn_guest_link(br_pdn *p, bool up) {
    if (!p) return;
    pthread_mutex_lock(&p->mu);
    if (!up) br_pdn_net_restore(&p->guest_net);
    else if (p->guest && !p->busy && !p->release_failed && p->radio && p->enabled &&
             !p->guest_net.state && br_pdn_net_guest_up(&p->guest_net))
        fprintf(stderr, "pdn: guest link unavailable (%d)\n", errno);
    pthread_mutex_unlock(&p->mu);
}

// Without another call of iOS on the link the host may call again.
void br_pdn_guest_refused(br_pdn *p) {
    if (!p) return;
    pthread_mutex_lock(&p->mu);
    if (p->guest && !p->guest_net.state) {
        p->guest = false;
        advance(p);
    }
    pthread_mutex_unlock(&p->mu);
}

void br_pdn_destroy(br_pdn *p) {
    if (!p) return;
    pthread_mutex_lock(&p->mu);
    p->stopping = true;
    advance(p);
    pthread_mutex_unlock(&p->mu);
    pthread_join(p->worker, NULL);
    br_pdn_net_restore(&p->guest_net);
    pthread_cond_destroy(&p->changed);
    pthread_mutex_destroy(&p->mu);
    close(p->wake);
    free(p->scratch);
    free(p);
}
