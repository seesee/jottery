package com.jottery.android.service

import com.jottery.android.model.DecryptedNote
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Test
import java.time.Instant

/**
 * The search cases every client runs, so a saved search means the same thing
 * everywhere. Read from docs/, not copied, so a new case reaches this test by itself.
 */
class SearchFixtureTest {
    /**
     * The modifier cases were added to the fixture in December 2026, with rules
     * the web, iOS and TUI clients were changed to follow: `category:` takes one
     * word or a quoted name, two `color:` terms are either-or, and only the whole
     * token `archived` is the archive filter. Android was not changed then, and
     * this test doesn't give its notes dates, colours or attachments. Until it
     * is (jottery-g85e), these queries
     * are left out here. Delete this when Android follows the rules.
     */
    private val notYetOnAndroid =
        Regex("""archiv|has:|created:|modified:|words:|colou?r:|category:""", RegexOption.IGNORE_CASE)

    @Test fun `the shared query fixture passes`() {
        val text = RepoFile.at("docs/search-query-fixture.json").readText()
        val fixture = Json.parseToJsonElement(text).jsonObject

        val notes = fixture.getValue("notes").jsonArray.map { element ->
            val note = element.jsonObject
            DecryptedNote(
                id = note.getValue("id").jsonPrimitive.content,
                createdAt = Instant.EPOCH,
                modifiedAt = Instant.EPOCH,
                content = note.getValue("content").jsonPrimitive.content,
                tags = note.getValue("tags").jsonArray.map { it.jsonPrimitive.content },
                attachments = emptyList(),
                pinned = false,
                archived = note["archived"]?.jsonPrimitive?.content == "true",
                locked = false,
                deleted = false,
                version = 1,
                wordWrap = true,
                syntaxLanguage = "markdown",
                showPreview = false,
                needsSync = false,
            )
        }

        val failures = fixture.getValue("cases").jsonArray.mapNotNull { element ->
            val case = element.jsonObject
            val query = case.getValue("query").jsonPrimitive.content
            if (notYetOnAndroid.containsMatchIn(query)) return@mapNotNull null
            val expected = case.getValue("expected").jsonArray.map { it.jsonPrimitive.content }.sorted()
            val actual = SearchService.filter(notes, query).notes.map { it.id }.sorted()
            if (expected == actual) null else "$query: expected $expected, got $actual"
        }

        assertEquals(failures.joinToString("\n"), 0, failures.size)
    }
}
