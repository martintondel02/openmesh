// SPDX-License-Identifier: AGPL-3.0-or-later
// Test declarations shared by the host/PlatformIO test runner.
#ifndef OPENMESH_TEST_DECLS_H
#define OPENMESH_TEST_DECLS_H

// Crypto and encodings.
void test_sha256_vectors();
void test_hmac_sha256_vectors();
void test_hkdf_sha256_vectors();
void test_ed25519_rfc8032();
void test_x25519_rfc7748();
void test_identity_node_id_address_class();
void test_channel_key_and_id();
void test_seed_at_rest_roundtrip();

// Frame codec.
void test_frame_known_bytes();
void test_frame_aad_ignores_ttl();
void test_frame_decode_rejects();
void test_frame_relay_ttl();
void test_sealed_body_layout();

// Announce.
void test_announce_roundtrip_and_verify();
void test_announce_rejects_tampering();
void test_announce_hops_from_ttl();

// Messages.
void test_app_message_cbor_roundtrip();
void test_ack_cbor_roundtrip();
void test_manifest_cbor_roundtrip();
void test_store_offer_want_cbor();
void test_group_message_roundtrip();

// Protocol services.
void test_dedup_cache();
void test_store_queue();
void test_store_serialization();
void test_sequence_slot_persistence();
void test_engine_sequence_persistence();
void test_rng_fail_closed();
void test_atomic_store_records();
void test_airtime_and_budget();
void test_gps_nmea();
void test_battery_ocv();
void test_companion_chunk_roundtrip();
void test_companion_slip_escaping();
void test_companion_crc_rejects_corruption();
void test_resource_blob_roundtrip();

// Engine integration (multi-node, no radio).
void test_engine_announce_and_peer_book();
void test_engine_direct_message_and_ack();
void test_engine_relay_decrements_ttl();
void test_engine_relay_hold_queues_burst_copies();
void test_radio_health_reports_a_single_error_once();
void test_radio_health_dead_receive_path_escalates_and_recovers();
void test_radio_health_recovery_that_fails_again_is_a_failed_recovery();
void test_radio_health_device_reset_needs_a_healthy_start_and_is_rate_limited();
void test_radio_health_is_wrap_safe();
void test_engine_manifest_counts_as_resource_for_companion_relay_deferral();
void test_relay_priority_for_companion_traffic();
void test_engine_channel_position();
void test_engine_store_forward_handshake();
void test_engine_config_and_companion_views();

// Regulatory policy (v0.5.0).
void test_region_table_v2();
void test_profile_bandwidth_validation();
void test_board_power_caps();
void test_effective_power_policy();
void test_duty_override_policy();
void test_frequency_override_and_config();
void test_regulatory_override_persistence();
void test_relay_config_persistence();

// Hardware status indicators (unreleased working-tree change on top of v0.7.2).
void test_indicator_pattern_lifecycle();
void test_indicator_event_patterns();
void test_indicator_quiet_and_sound_policy();
void test_indicator_no_hardware();
void test_indicator_heartbeat_and_priority();
void test_indicator_event_mapping();
void test_indicator_config_roundtrip();
void test_indicator_config_v3_migration();
void test_indicator_cooldown_and_queue_bounds();
void test_indicator_config_v2_migration();
void test_board_indicator_capabilities();

// v0.9 opt-in repeater / room-server page cache.
void test_page_cache_put_get_lru_quota_dedup();
void test_page_cache_persistence_and_restart();
void test_page_cache_disabled_noop();
void test_page_flow_c_request_policy();
void test_page_cache_engine_public_channel_and_flow_c();
void test_page_config_v4_migration();
void test_board_page_cache_budget();

// Golden-vector replay (protocol/vectors/*.json; skipped when absent).
void test_vectors_frame();
void test_vectors_identity();
void test_vectors_announce();
void test_vectors_seal();
void test_vectors_app_message();
void test_vectors_resource();
void test_vectors_companion();

#endif  // OPENMESH_TEST_DECLS_H
