// SPDX-License-Identifier: AGPL-3.0-or-later
// Wear-leveled outbound sequence persistence (ADR-0017 §2 "Firmware", item 1).
//
// Two alternating slots hold a fixed-size record {magic, epoch, next_seq, crc32}. Every
// allocation writes the *older* slot, then reads it back and verifies it before the sequence
// number may be used on the wire. On boot the valid slot with the highest (epoch, next_seq) wins;
// if both slots are present but invalid, no sequence can be allocated and the engine refuses to
// transmit (fail closed). A factory reset bumps the epoch, so records from before the reset can
// never win the boot comparison again.
//
// The store is deliberately independent of the protocol engine: it only needs the injected
// StorageBackend and the portable CRC32 helper from om_store.h.
#ifndef OPENMESH_OM_SEQUENCE_H
#define OPENMESH_OM_SEQUENCE_H

#include <cstddef>
#include <cstdint>

#include "openmesh/om_store.h"

namespace om {

class SequenceStore {
public:
    // On-flash slot record (big-endian, 16 bytes):
    //   0..3  magic "OQ01"
    //   4..7  epoch
    //   8..11 next_seq (the next value to hand out)
    //  12..15 crc32 of bytes 0..11
    static constexpr size_t kSlotBytes = 16;
    static constexpr size_t kSlotPayloadBytes = 12;
    static constexpr uint32_t kInitialEpoch = 1;
    static constexpr uint32_t kMaxSequence = 0xFFFFFFFEu;  // 0xFFFFFFFF is reserved/invalid

    // Pre-ADR-0017 blob, read once and migrated. New writes never use it.
    static constexpr const char* kLegacyName = "om_seq.bin";
    static constexpr const char* kSlotName[2] = {"om_seq.s0", "om_seq.s1"};

    enum class Fault : uint8_t {
        None = 0,
        Unavailable,   // both present slots invalid, legacy corrupt, or no storage
        WriteFailed,   // save or read-back verification failed
    };

    SequenceStore() = default;

    // Loads both slots (or migrates the legacy blob on a fresh device). `storage` may be null,
    // in which case available() is false. A device with genuinely empty storage (neither slot
    // nor legacy blob present) is initialised with epoch 1, next_seq 1, and that record is
    // committed before available() becomes true.
    void begin(StorageBackend* storage);

    bool available() const { return available_; }
    uint32_t epoch() const { return epoch_; }
    uint32_t nextSeq() const { return next_seq_; }
    uint8_t activeSlot() const { return active_slot_; }
    Fault fault() const { return fault_; }

    // Commits next_seq to the older slot and only then returns the sequence to use. Returns
    // false (and leaves the counter untouched) when no valid state exists or the write/read-back
    // verification fails. A failed allocation must abort the frame, never transmit it.
    bool allocate(uint32_t& seq);

    // Explicitly invalidates the epoch: removes both slots and the legacy blob, writes a fresh
    // record with epoch+1 and `start_seq` to slot 0, and verifies it. Old sequence values can
    // never be selected again after a successful reset.
    bool factoryReset(uint32_t start_seq = 1);

    // Exposed for host tests: decodes one slot record (magic + CRC). False for missing, short,
    // wrong-magic or CRC-corrupt records.
    static bool decodeSlot(const uint8_t* data, size_t len, uint32_t& epoch, uint32_t& next_seq);

private:
    bool readSlot(uint8_t index, bool& present, uint32_t& epoch, uint32_t& next_seq);
    bool writeSlot(uint8_t index, uint32_t epoch, uint32_t next_seq);
    int migrateLegacy();  // 1 = migrated, 0 = absent, -1 = corrupt/unavailable
    uint8_t olderSlot() const;
    void markUnavailable(Fault fault);

    StorageBackend* storage_ = nullptr;
    bool available_ = false;
    uint32_t epoch_ = 0;
    uint32_t next_seq_ = 0;
    uint8_t active_slot_ = 0;
    bool slot_valid_[2] = {false, false};
    Fault fault_ = Fault::None;
};

}  // namespace om

#endif  // OPENMESH_OM_SEQUENCE_H
