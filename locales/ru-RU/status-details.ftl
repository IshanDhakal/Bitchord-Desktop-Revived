### App interface.

status-waiting-transfer = Ожидание, пока перенос закончит добавление понравившихся…
status-playlist-created = Плейлист создан
status-playlist-added = Добавлено в плейлист
status-playlist-updated = Плейлист обновлён
status-picture-unreadable = Не удалось прочитать изображение. Попробуйте JPEG, PNG или WebP.
status-playlist-sorted = Плейлист отсортирован
status-playlist-sort-failed = Не удалось отсортировать плейлист
status-library-saved = Сохранено в медиатеке
status-library-removed = Удалено из медиатеки
status-unsubscribed = Подписка отменена
status-subscribe-failed = Не удалось подписаться
status-unsubscribe-failed = Не удалось отписаться
status-removed-liked = Убрано из понравившихся
status-download-already = Уже скачано
status-age-restricted = действует ограничение по возрасту
# { $shown } is { $count } written short: "1.2M".
status-plays = { $count ->
    [one] { $shown } прослушивание
    [few] { $shown } прослушивания
    [many] { $shown } прослушиваний
   *[other] { $shown } прослушивания
}
status-subscribers = { $count ->
    [one] { $shown } подписчик
    [few] { $shown } подписчика
    [many] { $shown } подписчиков
   *[other] { $shown } подписчика
}
discord-view-artist = К исполнителю
discord-view-album = К альбому
