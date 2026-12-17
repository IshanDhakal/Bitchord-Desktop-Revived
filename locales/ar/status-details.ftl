### App interface.

status-waiting-transfer = بانتظار انتهاء النقل للإضافة إلى الموسيقى التي أعجبتك…
status-playlist-created = تم إنشاء قائمة التشغيل
status-playlist-added = تمت الإضافة إلى قائمة التشغيل
status-playlist-updated = تم تحديث قائمة التشغيل
status-picture-unreadable = تعذّرت قراءة تلك الصورة. جرّب JPEG أو PNG أو WebP.
status-playlist-sorted = تم فرز قائمة التشغيل
status-playlist-sort-failed = تعذّر فرز قائمة التشغيل
status-library-saved = تم الحفظ في المكتبة
status-library-removed = تمت الإزالة من المكتبة
status-unsubscribed = تم إلغاء الاشتراك
status-subscribe-failed = تعذّر الاشتراك
status-unsubscribe-failed = تعذّر إلغاء الاشتراك
status-removed-liked = تمت الإزالة من الأغاني التي أعجبتك
status-download-already = تم التنزيل مسبقاً
status-age-restricted = المحتوى مقيّد بفئة عمرية
# { $shown } is { $count } written short: "1.2M".
status-plays = { $count ->
    [zero] { $shown } استماع
    [one] استماع واحد
    [two] استماعان
    [few] { $shown } استماعات
    [many] { $shown } استماعاً
   *[other] { $shown } استماع
}
status-subscribers = { $count ->
    [zero] { $shown } مشترك
    [one] مشترك واحد
    [two] مشتركان
    [few] { $shown } مشتركين
    [many] { $shown } مشتركاً
   *[other] { $shown } مشترك
}
discord-view-artist = عرض الفنّان
discord-view-album = عرض الألبوم
