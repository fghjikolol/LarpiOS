// SPDX-License-Identifier: MIT
#ifndef ASOFT_BRIDGES_PDN_H
#define ASOFT_BRIDGES_PDN_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// The native backend owns one PDN per session. Guest proxies borrow it and
// must have joined their readers before destroy. Discovery never owns a PDN.
typedef struct br_pdn br_pdn;
br_pdn *br_pdn_create(const char *scratch, bool radio, bool enabled, unsigned slot);
br_pdn *br_pdn_create_with_apn(const char *scratch, const char *fallback_apn, bool radio, bool enabled, unsigned slot);
void br_pdn_destroy(br_pdn *p);
// One UI's own data line: the slot that automatic selection (slot 0) takes while its card is ready, and the APN that
// is tried first on that slot (NULL: not known), with its login (auth 1 PAP, 2 CHAP, 3 either; 0: none).
void br_pdn_prefer(br_pdn *p, unsigned slot, const char *apn, unsigned auth, const char *user, const char *password);
void br_pdn_configure(br_pdn *p, bool radio, bool enabled, unsigned slot);
void br_pdn_update_slot_map(br_pdn *p, unsigned primary_slot, unsigned secondary_slot, bool sole);
void br_pdn_invalidate_attach(br_pdn *p, int sub, unsigned slot);
// Slots are physical (1 or 2), subscriptions are QMI GW primary/secondary
// (0 or 1). Without One UI's line an automatic selection is safe only for a single usable SIM.
bool br_pdn_note_attach(br_pdn *p, int sub, unsigned slot, bool sole, const uint8_t *v, size_t n);
// Forward a guest StartNetwork on mux 8 only when this says so: the host keeps the mux while it has a SIM to call on.
bool br_pdn_guest_start(br_pdn *p);
void br_pdn_guest_link(br_pdn *p, bool up);
// The modem refused the guest's StartNetwork, or never got it.
void br_pdn_guest_refused(br_pdn *p);

#endif
