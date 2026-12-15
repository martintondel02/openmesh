package org.openmesh.android.data.db

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.sql.Connection
import java.sql.DriverManager

/**
 * JVM migration fixture test (ADR-0017 §2.1/§2.4): build a real v1 SQLite database, replay the
 * production v1 -> v2 statements against it, and verify both the resulting schema (against the
 * exported Room schema) and the sender-scoped row behaviour.
 */
class MigrationTest {

    private fun connect(): Connection = DriverManager.getConnection("jdbc:sqlite::memory:")

    private fun Connection.exec(sql: String) {
        createStatement().use { it.execute(sql.trimIndent()) }
    }

    private fun createV1Schema(db: Connection) {
        db.exec(
            """
            CREATE TABLE IF NOT EXISTS `messages` (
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
                `positionLat` REAL,
                `positionLon` REAL,
                `viaStore` INTEGER NOT NULL,
                PRIMARY KEY(`id`)
            )
            """,
        )
    }

    private fun Connection.insertV1(
        id: Long,
        peerId: String,
        fromId: String,
        text: String?,
        attachmentId: String? = null,
    ) {
        prepareStatement(
            """
            INSERT INTO messages (
                id, peerId, fromId, toId, kind, text, sentAtMs, receivedAtMs, outgoing, delivery,
                read, attachmentId, attachmentMime, attachmentSize, attachmentName,
                attachmentDurationMs, positionLat, positionLon, viaStore
            ) VALUES (?, ?, ?, ?, 'TEXT', ?, 1000, NULL, 0, 'DELIVERED', 0, ?, 'image/webp', 12, NULL, NULL, NULL, NULL, 0)
            """.trimIndent(),
        ).use { statement ->
            statement.setLong(1, id)
            statement.setString(2, peerId)
            statement.setString(3, fromId)
            statement.setString(4, peerId)
            statement.setString(5, text)
            statement.setString(6, attachmentId)
            statement.executeUpdate()
        }
    }

    private fun migrate() {
        val db = connect()
        createV1Schema(db)
        db.insertV1(7, "peerA", "aaaaaaaaaaaaaaaa", "from A")
        db.insertV1(8, "peerA", "   ", "blank sender")
        OpenMeshMigrationSql.MIGRATE_1_2.forEach { db.exec(it) }
        db.use { assertV2SchemaAndData(it) }
    }

    private fun assertV2SchemaAndData(db: Connection) {
        val columns = mutableMapOf<String, Triple<String, Boolean, Int>>()
        db.createStatement().use { statement ->
            statement.executeQuery("PRAGMA table_info(`messages`)").use { rows ->
                while (rows.next()) {
                    columns[rows.getString("name")] =
                        Triple(rows.getString("type"), rows.getInt("notnull") == 1, rows.getInt("pk"))
                }
            }
        }
        assertTrue(columns.containsKey("senderId"))
        assertEquals("TEXT", columns.getValue("senderId").first)
        assertTrue(columns.getValue("senderId").second)
        assertEquals(1, columns.getValue("senderId").third) // PK column order 1
        assertEquals(2, columns.getValue("id").third)
        assertTrue(columns.containsKey("attachmentSha256"))
        assertEquals("TEXT", columns.getValue("attachmentSha256").first)
        assertTrue(!columns.getValue("attachmentSha256").second)

        // Rows are backfilled from fromId (normalised) and blank senders become "unknown".
        db.createStatement().use { statement ->
            statement.executeQuery("SELECT senderId, text FROM messages ORDER BY id").use { rows ->
                assertTrue(rows.next())
                assertEquals("aaaaaaaaaaaaaaaa", rows.getString("senderId"))
                assertEquals("from A", rows.getString("text"))
                assertTrue(rows.next())
                assertEquals("unknown", rows.getString("senderId"))
                assertEquals("blank sender", rows.getString("text"))
            }
        }

        // A second sender reusing id 7 coexists with the first row.
        db.exec(
            """
            INSERT OR REPLACE INTO messages (
                senderId, id, peerId, fromId, toId, kind, text, sentAtMs, receivedAtMs, outgoing,
                delivery, read, attachmentId, attachmentMime, attachmentSize, attachmentName,
                attachmentDurationMs, attachmentSha256, positionLat, positionLon, viaStore
            ) VALUES ('bbbbbbbbbbbbbbbb', 7, 'peerB', 'bbbbbbbbbbbbbbbb', 'peerB', 'TEXT', 'from B',
                2000, NULL, 0, 'DELIVERED', 0, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0)
            """,
        )
        db.createStatement().use { statement ->
            statement.executeQuery("SELECT COUNT(*) FROM messages WHERE id = 7").use { rows ->
                assertTrue(rows.next())
                assertEquals(2, rows.getInt(1))
            }
            statement.executeQuery(
                "SELECT senderId, text FROM messages WHERE id = 7 ORDER BY senderId",
            ).use { rows ->
                assertTrue(rows.next())
                assertEquals("aaaaaaaaaaaaaaaa", rows.getString("senderId"))
                assertEquals("from A", rows.getString("text"))
                assertTrue(rows.next())
                assertEquals("bbbbbbbbbbbbbbbb", rows.getString("senderId"))
                assertEquals("from B", rows.getString("text"))
            }
        }

        // Replacing B again must not touch A.
        db.exec(
            "INSERT OR REPLACE INTO messages (senderId, id, peerId, fromId, toId, kind, text, " +
                "sentAtMs, receivedAtMs, outgoing, delivery, read, attachmentId, attachmentMime, " +
                "attachmentSize, attachmentName, attachmentDurationMs, attachmentSha256, " +
                "positionLat, positionLon, viaStore) VALUES ('bbbbbbbbbbbbbbbb', 7, 'peerB', " +
                "'bbbbbbbbbbbbbbbb', 'peerB', 'TEXT', 'from B v2', 3000, NULL, 0, 'DELIVERED', 0, " +
                "NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0)",
        )
        db.createStatement().use { statement ->
            statement.executeQuery(
                "SELECT COUNT(*) FROM messages WHERE id = 7",
            ).use { rows ->
                rows.next()
                assertEquals(2, rows.getInt(1))
            }
            statement.executeQuery(
                "SELECT text FROM messages WHERE id = 7 AND senderId = 'aaaaaaaaaaaaaaaa'",
            ).use { rows ->
                rows.next()
                assertEquals("from A", rows.getString(1))
            }
        }

        // The peerId index exists for thread queries.
        val indices = mutableListOf<String>()
        db.createStatement().use { statement ->
            statement.executeQuery("PRAGMA index_list(`messages`)").use { rows ->
                while (rows.next()) indices += rows.getString("name")
            }
        }
        assertTrue(indices.contains("index_messages_peerId"))
    }

    @Test
    fun `v1 fixture migrates to a sender-scoped v2 database`() {
        migrate()
    }

    @Test
    fun `migrated schema matches the exported Room v2 schema`() {
        val repoRoot = System.getProperty("openmesh.repoRoot")
            ?: error("openmesh.repoRoot system property missing")
        val schemaFile = File(
            repoRoot,
            "apps/android/app/schemas/org.openmesh.android.data.db.OpenMeshDatabase/2.json",
        )
        assertTrue("exported Room schema missing: ${schemaFile.path}", schemaFile.isFile)

        val db = connect()
        createV1Schema(db)
        OpenMeshMigrationSql.MIGRATE_1_2.forEach { db.exec(it) }

        val database = Json.parseToJsonElement(schemaFile.readText()).jsonObject["database"]!!
            .jsonObject
        val entity = database["entities"]!!.jsonArray
            .map { it.jsonObject }
            .first { it["tableName"]!!.jsonPrimitive.content == "messages" }

        val expectedFields = entity["fields"]!!.jsonArray.map { field ->
            val obj = field.jsonObject
            val column = obj["columnName"]!!.jsonPrimitive.content
            val affinity = obj["affinity"]!!.jsonPrimitive.content
            val notNull = obj["notNull"]!!.jsonPrimitive.content.toBoolean()
            Triple(column, affinity, notNull)
        }.toSet()

        val actual = mutableMapOf<String, Pair<String, Boolean>>()
        db.createStatement().use { statement ->
            statement.executeQuery("PRAGMA table_info(`messages`)").use { rows ->
                while (rows.next()) {
                    actual[rows.getString("name")] = rows.getString("type") to (rows.getInt("notnull") == 1)
                }
            }
        }
        assertEquals(expectedFields.size, actual.size)
        for ((column, affinity, notNull) in expectedFields) {
            assertNotNull("missing migrated column $column", actual[column])
            assertEquals("affinity of $column", affinity, actual.getValue(column).first)
            assertEquals("notNull of $column", notNull, actual.getValue(column).second)
        }

        val expectedPk = entity["primaryKey"]!!.jsonObject["columnNames"]!!.jsonArray
            .map { it.jsonPrimitive.content }
        val actualPk = mutableListOf<Pair<Int, String>>()
        db.createStatement().use { statement ->
            statement.executeQuery("PRAGMA table_info(`messages`)").use { rows ->
                while (rows.next()) {
                    val order = rows.getInt("pk")
                    if (order > 0) actualPk += order to rows.getString("name")
                }
            }
        }
        assertEquals(expectedPk, actualPk.sortedBy { it.first }.map { it.second })

        val expectedIndices = entity["indices"]!!.jsonArray.map { index ->
            index.jsonObject["name"]!!.jsonPrimitive.content
        }.toSet()
        val actualIndices = mutableSetOf<String>()
        db.createStatement().use { statement ->
            statement.executeQuery("PRAGMA index_list(`messages`)").use { rows ->
                while (rows.next()) actualIndices += rows.getString("name")
            }
        }
        assertTrue(actualIndices.containsAll(expectedIndices))
    }
}
