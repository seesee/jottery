import Foundation

/// Category names and tag colours as they travel between clients: the
/// `colorPalette` and `tagColors` fields of the web's settings, in a backup's
/// `settings` batch and under `settings` in a JSON export. Only these two
/// fields are read or written here; the web's other settings belong to the
/// device that made the file. Neither is synced through the server.
///
/// Inside a backup the batch as a whole is encrypted; in a JSON export, as with
/// the notes, the names are plain text.
struct ColourSettingsTransfer: Codable, Equatable, Sendable {

    struct Colour: Codable, Equatable, Sendable {
        var light: String?
        var dark: String?
        var displayName: String?

        init(light: String?, dark: String?, displayName: String?) {
            self.light = light
            self.dark = dark
            self.displayName = displayName
        }

        /// A field of the wrong type is ignored rather than failing the file.
        init(from decoder: Decoder) throws {
            let container = try decoder.container(keyedBy: CodingKeys.self)
            light = try? container.decodeIfPresent(String.self, forKey: .light)
            dark = try? container.decodeIfPresent(String.self, forKey: .dark)
            displayName = try? container.decodeIfPresent(String.self, forKey: .displayName)
        }
    }

    var colorPalette: [String: Colour]?
    /// Tag, lower-cased as the web keeps it, to colour key.
    var tagColors: [String: String]?

    /// The web's own light and dark values for each colour. The web reads the
    /// palette whole, so each entry has to carry them; iOS has no others.
    static let webPalette: [String: (light: String, dark: String)] = [
        "red": ("#FFE5E5", "#5C1A1A"),
        "orange": ("#FFF0E0", "#5C3A1A"),
        "yellow": ("#FFFACD", "#5C5520"),
        "green": ("#E5F5E5", "#1A4D1A"),
        "blue": ("#E5F0FF", "#1A3A5C"),
        "purple": ("#F0E5FF", "#3A1A5C"),
        "pink": ("#FFE5F0", "#5C1A3A"),
        "gray": ("#F0F0F0", "#2A2A2A"),
    ]

    /// A part with nothing in it is left out. The web replaces its palette and
    /// its tag colours with whatever a file holds, and the TUI clears the name
    /// of every colour a file lists without one, so an empty part written here
    /// would wipe what the other client has.
    init(_ colours: NoteColourSettings) {
        var palette: [String: Colour] = [:]
        var named = false
        for key in NoteColourSettings.keys {
            let hex = Self.webPalette[key]
            let name = colours.categoryNames[key]?.trimmingCharacters(in: .whitespacesAndNewlines)
            let displayName = name?.isEmpty == false ? name : nil
            named = named || displayName != nil
            palette[key] = Colour(light: hex?.light, dark: hex?.dark, displayName: displayName)
        }
        colorPalette = named ? palette : nil
        tagColors = colours.tagColours.isEmpty ? nil : colours.tagColours
    }

    /// Nothing to carry: such a file part is left out, not written empty.
    var isEmpty: Bool { colorPalette == nil && tagColors == nil }

    /// A part this client can't read is left out; the rest still counts.
    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        colorPalette = try? container.decodeIfPresent([String: Colour].self, forKey: .colorPalette)
        tagColors = try? container.decodeIfPresent([String: String].self, forKey: .tagColors)
    }

    /// `colours` with this file's names and tag colours laid over it: what the
    /// file names wins, and what it leaves out stays as it is. A colour or tag
    /// colour this client doesn't have is ignored.
    func applied(to colours: NoteColourSettings) -> NoteColourSettings {
        var result = colours
        for (key, colour) in colorPalette ?? [:] {
            guard let name = colour.displayName,
                  !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { continue }
            result.setCategoryName(name, for: key)
        }
        for (tag, key) in tagColors ?? [:] where NoteColourSettings.keys.contains(key) {
            result.setColour(key, forTag: tag)
        }
        return result
    }
}
