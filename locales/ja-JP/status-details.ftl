### App interface.

status-waiting-transfer = 移行処理が高く評価した曲への追加を終えるまで待機中…
status-playlist-created = プレイリストを作成しました
status-playlist-added = プレイリストに追加しました
status-removed-playlists =
    { $count ->
        [one] プレイリストから削除しました
       *[other] { $count } 件のプレイリストから削除しました
    }
status-added-playlists =
    { $count ->
        [one] プレイリストに追加しました
       *[other] { $count } 件のプレイリストに追加しました
    }
status-playlist-updated = プレイリストを更新しました
status-playlists-updated = プレイリストを更新しました
status-picture-unreadable = 画像を読み込めませんでした。JPEG、PNG、WebP のいずれかをお試しください。
status-playlist-sorted = プレイリストを並べ替えました
status-playlist-sort-failed = プレイリストを並べ替えられませんでした
status-library-saved = ライブラリに保存しました
status-library-removed = ライブラリから削除しました
status-speed-dial-unpinned = 「もう一度聴く」のピン留めを解除しました
status-speed-dial-pinned = 「もう一度聴く」にピン留めしました
status-unsubscribed = 登録を解除しました
status-subscribe-failed = 登録できませんでした
status-unsubscribe-failed = 登録を解除できませんでした
status-removed-liked = 高く評価した曲から削除しました
status-download-already = ダウンロード済みです
status-age-restricted = 年齢制限があります
# { $shown } is { $count } written short: "1.2M".
status-plays = { $count ->
    [one] { $shown } 回再生
   *[other] { $shown } 回再生
}
status-subscribers = { $count ->
    [one] 登録者数 { $shown } 人
   *[other] 登録者数 { $shown } 人
}
status-monthly-audience = { $count ->
    [one] 月間リスナー数 { $shown } 人
   *[other] 月間リスナー数 { $shown } 人
}
discord-view-artist = アーティストへ移動
discord-view-album = アルバムへ移動
status-settings-bad-value = 設定ファイル内の「{ $setting }」に、このアプリで使用できない値が含まれています。設定は変更されていません。
status-settings-file-unreadable = ファイルを読み込めませんでした。設定は変更されていません。
status-settings-file-empty = 設定ファイルに設定が含まれていません。設定は変更されていません。
status-settings-from-newer-app = より新しいバージョンのアプリの設定ファイルです。先にアプリを更新してください。設定は変更されていません。
status-settings-not-a-settings-file = このアプリの設定ファイルではないか、ファイルが破損しています。設定は変更されていません。
status-settings-imported = 設定をインポートしました。再起動中…
status-settings-export-failed = 設定をエクスポートできませんでした：{ $error }
status-settings-exported = 設定をエクスポートしました
