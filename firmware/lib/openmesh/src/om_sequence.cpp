// SPDX-License-Identifier: AGPL-3.0-or-later
#include "openmesh/om_sequence.h"

#include <cstring>

namespace om {

namespace {

constexpr uint8_t kSlotMagic[4] = {'O', 'Q', '0', '1'};
constexpr uint8_t kLegacyMagic[3] = {'O', 'M', 'Q'};
constexpr uint8_t kLegacyVersion = 1;

}  // namespace

bool SequenceStore::decodeSlot(const uint8_t* data, size_t len, uint32_t& epoch,
                               uint32_t& next_seq) {
    if (data == nullptr || len != kSlotBytes) return false;
    if (std::memcmp(data, kSlotMagic, sizeof(kSlotMagic)) != 0) return false;
    if (readU32Be(data + kSlotPayloadBytes) != crc32(data, kSlotPayloadBytes)) return false;
    epoch = readU32Be(data + 4);
    next_seq = readU32Be(data + 8);
    // next_seq 0 and 0xFFFFFFFF are never valid: they would either reuse the first value or
    // wrap the 32-bit wire field.
    if (next_seq == 0 || next_seq > kMaxSequence) return false;
    if (epoch == 0) return false;
    return true;
}

void SequenceStore::markUnavailable(Fault fault) {
    available_ = false;
    fault_ = fault;
}

bool SequenceStore::readSlot(uint8_t index, bool& present, uint32_t& epoch,
                             uint32_t& next_seq) {
    present = false;
    if (storage_ == nullptr || index > 1) return false;
    present = storage_->exists(kSlotName[index]);
    uint8_t buf[kSlotBytes];
    size_t len = 0;
    if (!storage_->load(kSlotName[index], buf, sizeof(buf), len)) return false;
    present = true;
    return decodeSlot(buf, len, epoch, next_seq);
}

bool SequenceStore::writeSlot(uint8_t index, uint32_t epoch, uint32_t next_seq) {
    if (storage_ == nullptr || index > 1) return false;
    if (next_seq == 0 || next_seq > kMaxSequence || epoch == 0) return false;
    uint8_t buf[kSlotBytes];
    std::memcpy(buf, kSlotMagic, sizeof(kSlotMagic));
    writeU32Be(buf + 4, epoch);
    writeU32Be(buf + 8, next_seq);
    writeU32Be(buf + kSlotPayloadBytes, crc32(buf, kSlotPayloadBytes));
    if (!storage_->save(kSlotName[index], buf, sizeof(buf))) return false;
    // Read-back verification is the commit point: a sequence number is never handed out until
    // the slot we wrote is the one the storage returns.
    uint8_t verify[kSlotBytes];
    size_t len = 0;
    if (!storage_->load(kSlotName[index], verify, sizeof(verify), len)) return false;
    if (len != sizeof(verify) || std::memcmp(buf, verify, sizeof(buf)) != 0) return false;
    uint32_t v_epoch = 0;
    uint32_t v_next = 0;
    return decodeSlot(verify, len, v_epoch, v_next) && v_epoch == epoch && v_next == next_seq;
}

int SequenceStore::migrateLegacy() {
    uint8_t legacy[8];
    size_t len = 0;
    if (!storage_->load(kLegacyName, legacy, sizeof(legacy), len)) {
        if (storage_->exists(kLegacyName)) {
            markUnavailable(Fault::Unavailable);
            return -1;
        }
        return 0;
    }
    if (len != sizeof(legacy) || std::memcmp(legacy, kLegacyMagic, sizeof(kLegacyMagic)) != 0 ||
        legacy[3] != kLegacyVersion) {
        // A corrupt legacy blob on an otherwise empty device is not a safe "fresh" state: refuse
        // to invent a counter rather than silently reuse old sequence numbers.
        markUnavailable(Fault::Unavailable);
        return -1;
    }
    const uint32_t last = readU32Be(legacy + 4);
    if (last >= kMaxSequence) {
        markUnavailable(Fault::Unavailable);
        return -1;
    }
    epoch_ = kInitialEpoch;
    next_seq_ = last + 1;
    if (!writeSlot(0, epoch_, next_seq_)) {
        markUnavailable(Fault::WriteFailed);
        return -1;
    }
    slot_valid_[0] = true;
    slot_valid_[1] = false;
    active_slot_ = 0;
    available_ = true;
    fault_ = Fault::None;
    // Migration is complete only after the new slot verified. Removing the old blob is best
    // effort: if it fails the next boot still prefers the valid slot.
    storage_->remove(kLegacyName);
    return 1;
}

void SequenceStore::begin(StorageBackend* storage) {
    storage_ = storage;
    available_ = false;
    fault_ = Fault::None;
    epoch_ = 0;
    next_seq_ = 0;
    active_slot_ = 0;
    slot_valid_[0] = false;
    slot_valid_[1] = false;
    if (storage_ == nullptr) {
        markUnavailable(Fault::Unavailable);
        return;
    }

    bool present[2] = {false, false};
    uint32_t epoch[2] = {0, 0};
    uint32_t next_seq[2] = {0, 0};
    const bool valid0 = readSlot(0, present[0], epoch[0], next_seq[0]);
    const bool valid1 = readSlot(1, present[1], epoch[1], next_seq[1]);
    slot_valid_[0] = valid0;
    slot_valid_[1] = valid1;

    if (valid0 || valid1) {
        uint8_t best = 0;
        if (valid0 && valid1) {
            // Maximum valid slot, ordered by the reset generation first and the counter second.
            if (epoch[1] > epoch[0] || (epoch[1] == epoch[0] && next_seq[1] > next_seq[0])) best = 1;
        } else if (valid1) {
            best = 1;
        }
        active_slot_ = best;
        epoch_ = epoch[best];
        next_seq_ = next_seq[best];
        available_ = true;
        return;
    }

    if (present[0] || present[1]) {
        // At least one slot exists but neither is decodable. This is the ADR fail-closed case:
        // do not initialise over corrupt state, because that could reuse a sequence.
        markUnavailable(Fault::Unavailable);
        return;
    }

    const int migrated = migrateLegacy();
    if (migrated > 0) return;
    if (migrated < 0) return;  // corrupt legacy blob: stay fail-closed, do not initialise

    // Genuinely fresh storage: initialise and commit slot 0 before the first transmission.
    epoch_ = kInitialEpoch;
    next_seq_ = 1;
    if (!writeSlot(0, epoch_, next_seq_)) {
        markUnavailable(Fault::WriteFailed);
        return;
    }
    slot_valid_[0] = true;
    slot_valid_[1] = false;
    active_slot_ = 0;
    available_ = true;
}

uint8_t SequenceStore::olderSlot() const {
    if (!slot_valid_[0] && !slot_valid_[1]) return 0;
    if (!slot_valid_[0]) return 0;
    if (!slot_valid_[1]) return 1;
    // Both valid: the active slot holds the highest counter, so write the other one. `active_slot_`
    // is updated after every committed write, which also resolves a tie deterministically.
    return (uint8_t)(active_slot_ ^ 1u);
}

bool SequenceStore::allocate(uint32_t& seq) {
    if (!available_ || storage_ == nullptr) return false;
    if (next_seq_ == 0 || next_seq_ >= kMaxSequence) {
        markUnavailable(Fault::Unavailable);
        return false;
    }
    const uint32_t value = next_seq_;
    const uint32_t advanced = next_seq_ + 1;
    const uint8_t target = olderSlot();
    if (!writeSlot(target, epoch_, advanced)) {
        fault_ = Fault::WriteFailed;
        // Do not advance the in-RAM counter: the sequence was never committed, so it must never
        // be handed out. The other slot still holds the previous committed value.
        return false;
    }
    next_seq_ = advanced;
    active_slot_ = target;
    slot_valid_[target] = true;
    fault_ = Fault::None;
    seq = value;
    return true;
}

bool SequenceStore::factoryReset(uint32_t start_seq) {
    if (storage_ == nullptr) {
        markUnavailable(Fault::Unavailable);
        return false;
    }
    if (start_seq == 0 || start_seq > kMaxSequence) {
        markUnavailable(Fault::Unavailable);
        return false;
    }
    uint32_t next_epoch = available_ ? epoch_ + 1 : kInitialEpoch;
    // A full 32-bit epoch wrap would let a pre-reset record compare as newer; refuse instead.
    if (next_epoch == 0 || next_epoch > 0xFFFFFFFFu - 1u) {
        markUnavailable(Fault::Unavailable);
        return false;
    }
    // Commit the new epoch into the older slot first. If the write or read-back fails, the other
    // slot still holds the pre-reset state, so a failed reset cannot silently look "fresh".
    const uint8_t target = olderSlot();
    epoch_ = next_epoch;
    next_seq_ = start_seq;
    if (!writeSlot(target, epoch_, next_seq_)) {
        markUnavailable(Fault::WriteFailed);
        return false;
    }
    slot_valid_[target] = true;
    active_slot_ = target;
    available_ = true;
    fault_ = Fault::None;
    // Retire the other slot and the legacy blob. If a remove fails, the old slot has a lower
    // epoch and therefore cannot win the boot comparison.
    storage_->remove(kSlotName[target ^ 1u]);
    storage_->remove(kLegacyName);
    slot_valid_[target ^ 1u] = false;
    return true;
}

}  // namespace om
