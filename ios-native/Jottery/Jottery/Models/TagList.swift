import Foundation

/// How tags are added to a note, by the rule every client follows: a tag keeps
/// the case it was typed in, and two tags that differ only in case are the same
/// tag, so adding one when the other is there changes nothing.
enum TagList {

    /// Whether `tags` already holds `tag`, in any case.
    static func contains(_ tags: [String], _ tag: String) -> Bool {
        let wanted = key(tag)
        return tags.contains { key($0) == wanted }
    }

    /// `tags` with each of `new` that isn't there yet, in any case, appended as
    /// typed. Blank tags are left out, and so is a repeat within `new`.
    static func adding(_ new: [String], to tags: [String]) -> [String] {
        var result = tags
        for tag in new {
            let trimmed = tag.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty, !contains(result, trimmed) else { continue }
            result.append(trimmed)
        }
        return result
    }

    private static func key(_ tag: String) -> String {
        SearchService.normalise(tag.trimmingCharacters(in: .whitespacesAndNewlines))
    }
}
