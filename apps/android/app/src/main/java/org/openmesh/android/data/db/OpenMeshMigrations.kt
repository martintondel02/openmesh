package org.openmesh.android.data.db

import androidx.room.migration.Migration
import androidx.sqlite.db.SupportSQLiteDatabase

/**
 * Room migrations for the Android message cache.
 *
 * The SQL lives in plain string lists so a JVM test can replay it against a real SQLite fixture
 * (v(N) -> v(N+1)) without an emulator or Robolectric. Production applies exactly the same
 * statements through [Migration.migrate].
 */
object OpenMeshMigrationSql {

    /**
     * v1 -> v2 (ADR-0017 §2.1/§2.4):
     *  * message rows gain a normalised `senderId`; the primary key becomes `(senderId, id)` so two
     *    senders can hold the same numeric message id;
     *  * rows are backfilled from the existing `fromId` (empty/blank -> `unknown`);
     *  * `attachmentSha256` stores the checksum captured atomically with the bytes;
     *  * a `peerId` index keeps thread queries fast.
     */
    val MIGRATE_1_2: List<String> = listOf(
        "DROP TABLE IF EXISTS `messages_new`",
        """
        CREATE TABLE IF NOT EXISTS `messages_new` (
            `senderId` TEXT NOT NULL,
            `id` INTEGER NOT NULL,
            `peerId` TEXT NOT NULL,
            `fromId` TEXT NOT NULL,
            `toId` TEXT NOT NULL,
            `kind` TEXT NOT NULL,
            `text` TEXT,
            `sentAtMs` INTEGER NOT NULL,
            `receivedAtMs` INTEGER,
            `outgoing` INTEGER NOT NULL,
            `delivery` TEXT NOT NULL,
            `read` INTEGER NOT NULL,
            `attachmentId` TEXT,
            `attachmentMime` TEXT,
            `attachmentSize` INTEGER,
            `attachmentName` TEXT,
            `attachmentDurationMs` INTEGER,
            `attachmentSha256` TEXT,
            `positionLat` REAL,
            `positionLon` REAL,
            `viaStore` INTEGER NOT NULL,
            PRIMARY KEY(`senderId`, `id`)
        )
        """.trimIndent(),
        """
        INSERT OR REPLACE INTO `messages_new` (
            `senderId`, `id`, `peerId`, `fromId`, `toId`, `kind`, `text`, `sentAtMs`,
            `receivedAtMs`, `outgoing`, `delivery`, `read`, `attachmentId`, `attachmentMime`,
            `attachmentSize`, `attachmentName`, `attachmentDurationMs`, `attachmentSha256`,
            `positionLat`, `positionLon`, `viaStore`
        )
        SELECT
            CASE
                WHEN TRIM(COALESCE(`fromId`, '')) = '' THEN 'unknown'
                ELSE LOWER(TRIM(`fromId`))
            END,
            `id`, `peerId`, `fromId`, `toId`, `kind`, `text`, `sentAtMs`, `receivedAtMs`,
            `outgoing`, `delivery`, `read`, `attachmentId`, `attachmentMime`, `attachmentSize`,
            `attachmentName`, `attachmentDurationMs`, NULL, `positionLat`, `positionLon`, `viaStore`
        FROM `messages`
        """.trimIndent(),
        "DROP TABLE `messages`",
        "ALTER TABLE `messages_new` RENAME TO `messages`",
        "CREATE INDEX IF NOT EXISTS `index_messages_peerId` ON `messages` (`peerId`)",
    )
}

/**
 * Room-facing wrapper. Kept separate from [OpenMeshMigrationSql] so the JVM migration fixture test
 * does not load Android/Room classes.
 */
object OpenMeshMigrations {
    val MIGRATION_1_2: Migration = object : Migration(1, 2) {
        override fun migrate(db: SupportSQLiteDatabase) {
            OpenMeshMigrationSql.MIGRATE_1_2.forEach(db::execSQL)
        }
    }

    val ALL: Array<Migration> = arrayOf(MIGRATION_1_2)
}
