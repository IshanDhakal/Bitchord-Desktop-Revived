### App interface.

status-waiting-transfer = Waiting for the transfer to finish adding to Liked Music…
status-playlist-created = Playlist created
status-playlist-added = Added to playlist
status-added-playlists =
    { $count ->
        [one] Adding to playlist…
       *[other] Adding to { $count } playlists…
    }
status-removed-playlists =
    { $count ->
        [one] Removed from playlist
       *[other] Removed from { $count } playlists
    }
# { $error } is why YouTube Music refused the add.
status-playlist-add-failed = Couldn't add to the playlist: { $error }
status-playlist-updated = Playlist updated
status-playlists-updated = Playlists updated
status-picture-unreadable = Couldn't read that picture. Try a JPEG, PNG or WebP.
status-playlist-sorted = Playlist sorted
status-playlist-sort-failed = Couldn't sort the playlist
status-library-saved = Saved to library
status-library-removed = Removed from library
status-speed-dial-pinned = Pinned to Listen again
status-speed-dial-unpinned = Unpinned from Listen again
status-unsubscribed = Unsubscribed
status-subscribe-failed = Couldn't subscribe
status-unsubscribe-failed = Couldn't unsubscribe
status-removed-liked = Removed from liked songs
status-download-already = Downloaded already
status-age-restricted = it's age-restricted
status-upload-premium = uploaded songs need YouTube Music Premium in this app for now
# { $error } is why YouTube Music refused the removal.
status-playlist-remove-failed = Couldn't remove from the playlist: { $error }
# { $shown } is { $count } written short: "1.2M".
status-plays = { $count ->
    [one] { $shown } play
   *[other] { $shown } plays
}
status-subscribers = { $count ->
    [one] { $shown } subscriber
   *[other] { $shown } subscribers
}
status-monthly-audience = { $count ->
    [one] { $shown } monthly listener
   *[other] { $shown } monthly listeners
}
discord-view-artist = View artist
discord-view-album = View album
status-settings-exported = Settings exported
status-settings-export-failed = Couldn't export the settings: { $error }
status-settings-imported = Settings imported. Restarting…
status-settings-not-a-settings-file = That isn't a settings file from this app, or it's damaged. Nothing was changed.
status-settings-from-newer-app = Those settings are from a newer version of the app. Update it first. Nothing was changed.
status-settings-file-empty = That settings file has no settings in it. Nothing was changed.
status-settings-file-unreadable = Couldn't read that file. Nothing was changed.
status-settings-bad-value = That settings file has a value the app can't use for “{ $setting }”. Nothing was changed.
