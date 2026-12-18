#pragma once

#include "hooks/wire/PacketRouter.h"

// ---------------------------------------------------------------------------
// TicketWarmup — active cold-start AppOwnershipTicket fetcher (EMsg 857/858).
//
// Forging an ownership ticket requires at least one valid signed source ticket
// for the active Steam account. On a fresh account with no cached tickets in
// localconfig.vdf or the registry, this module sends a non-blocking
// ClientGetAppOwnershipTicket request for a universal free app (480, fallback
// 7) and passively caches any valid ClientGetAppOwnershipTicketResponse frame
// observed on RecvPkt.
// ---------------------------------------------------------------------------
namespace ac::hooks::TicketWarmup {

// Schedules a non-blocking warmup send on the worker pool if no source ticket
// has been observed yet and cooldown/attempt limits allow. Safe to call from
// Steam's network or IPC threads.
void RequestWarmup(const char* reason);

// Passively observes an inbound kClientGetAppOwnershipTicketResponse (858)
// frame, caches valid tickets into CredentialStore's in-memory store, and
// advances the warmup state machine. Never mutates the packet.
void OnRecvOwnershipTicketResponse(const WireFrame& frame);

// Marks warmup as Ready once a valid forge source is already available locally
// (registry or ConfigStore cache), avoiding unnecessary wire traffic.
void MarkReady();

} // namespace ac::hooks::TicketWarmup
