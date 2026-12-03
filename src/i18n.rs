//! 命令行输出的国际化（i18n）。
//!
//! 默认 `en-US`；支持 `en/en-US`、`zh-CN`、`fr/fr-FR`、`ru/ru-RU`、`es/es-ES`、`ar/ar-SA`。
//! 语言来源优先级：命令行 `--language <LANG>`（任意位置）> 环境变量 `FASTBOOT_LANG` > 系统 `LANG`/`LC_ALL`。
//! 协议对齐输出（`OKAY [..]` / `FAILED (remote: ..)` / `Finished. Total time: ..` 等）
//! 与原生 fastboot 保持一致，恒为英文，不参与翻译。

use std::sync::atomic::{AtomicUsize, Ordering};

/// 支持的语言。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En = 0,
    ZhCn = 1,
    Fr = 2,
    Ru = 3,
    Es = 4,
    Ar = 5,
}

const LANG_COUNT: usize = 6;
static CURRENT: AtomicUsize = AtomicUsize::new(Lang::En as usize);

/// 当前语言。
pub fn lang() -> Lang {
    match CURRENT.load(Ordering::SeqCst) {
        1 => Lang::ZhCn,
        2 => Lang::Fr,
        3 => Lang::Ru,
        4 => Lang::Es,
        5 => Lang::Ar,
        _ => Lang::En,
    }
}

/// 解析语言标识（大小写不敏感；`en`/`en-US`、`zh`/`zh-CN` 等别名均可）。
pub fn parse(s: &str) -> Option<Lang> {
    let v = s.trim().to_ascii_lowercase().replace('_', "-");
    match v.as_str() {
        "en" | "en-us" | "en-gb" | "english" => Some(Lang::En),
        "zh" | "zh-cn" | "zh-hans" | "zh-sg" | "chinese" => Some(Lang::ZhCn),
        "fr" | "fr-fr" | "fr-ca" | "french" => Some(Lang::Fr),
        "ru" | "ru-ru" | "russian" => Some(Lang::Ru),
        "es" | "es-es" | "es-mx" | "es-ar" | "spanish" => Some(Lang::Es),
        "ar" | "ar-sa" | "ar-eg" | "arabic" => Some(Lang::Ar),
        _ => None,
    }
}

fn set(l: Lang) {
    CURRENT.store(l as usize, Ordering::SeqCst);
}

/// 从参数列表提取 `--language <v>` / `--language=<v>` / `--lang <v>` / `--lang=<v>`
/// （可在任意位置），设置语言并返回剩余参数。
pub fn extract_from_args(args: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        let inline = a
            .strip_prefix("--language=")
            .or_else(|| a.strip_prefix("--lang="));
        if let Some(v) = inline {
            if let Some(l) = parse(v) {
                set(l);
            } else {
                eprintln!("fastboot: warning: unsupported language '{v}', using en-US");
            }
            i += 1;
        } else if a == "--language" || a == "--lang" {
            if let Some(v) = args.get(i + 1) {
                if let Some(l) = parse(v) {
                    set(l);
                } else {
                    eprintln!("fastboot: warning: unsupported language '{v}', using en-US");
                }
                i += 2;
            } else {
                eprintln!("fastboot: warning: --language requires a value, using en-US");
                i += 1;
            }
        } else {
            out.push(a.clone());
            i += 1;
        }
    }
    out
}

/// 命令行未指定时的环境回退：`FASTBOOT_LANG` > `LC_ALL` > `LANG`。
pub fn detect_env() {
    for var in ["FASTBOOT_LANG", "LC_ALL", "LANG"] {
        if let Ok(v) = std::env::var(var) {
            // LANG 形如 zh_CN.UTF-8，取 '.' 前部分
            let head = v.split(['.', '@']).next().unwrap_or("");
            if let Some(l) = parse(head) {
                set(l);
                return;
            }
        }
    }
}

/// 消息目录：键 → 六种语言模板。模板中 `{0}`/`{1}` 为位置参数。
static MSGS: &[(&str, [&str; LANG_COUNT])] = &[
    (
        "see_help",
        [
            "(use --help to list available commands)",
            "（使用 --help 查看可用命令）",
            "(utilisez --help pour lister les commandes)",
            "(используйте --help для списка команд)",
            "(use --help para ver los comandos disponibles)",
            "(استخدم --help لعرض الأوامر المتاحة)",
        ],
    ),
    (
        "unknown_command",
        [
            "Unknown command: {0}",
            "未知命令: {0}",
            "Commande inconnue : {0}",
            "Неизвестная команда: {0}",
            "Comando desconocido: {0}",
            "أمر غير معروف: {0}",
        ],
    ),
    (
        "missing_value",
        [
            "Error: {0} requires a value ({1})",
            "Error: {0} 缺少{1}参数",
            "Erreur : {0} nécessite une valeur ({1})",
            "Ошибка: {0} требует значение ({1})",
            "Error: {0} requiere un valor ({1})",
            "خطأ: {0} يتطلب قيمة ({1})",
        ],
    ),
    (
        "missing_arg",
        [
            "{0}: missing {1}",
            "{0} 缺少{1}",
            "{0} : {1} manquant",
            "{0}: отсутствует {1}",
            "{0}: falta {1}",
            "{0}: {1} مفقود",
        ],
    ),
    // ---- 参数名词 ----
    (
        "n_serial",
        [
            "serial number",
            "序列号",
            "numéro de série",
            "серийный номер",
            "número de serie",
            "الرقم التسلسلي",
        ],
    ),
    (
        "n_slot",
        ["slot", "槽位", "slot", "слот", "ranura", "الخانة"],
    ),
    (
        "n_cmdline",
        [
            "kernel cmdline",
            "内核命令行",
            "ligne de commande noyau",
            "командная строка ядра",
            "línea de comandos del kernel",
            "سطر أوامر النواة",
        ],
    ),
    (
        "n_base",
        [
            "kernel base address",
            "内核基地址",
            "adresse de base du noyau",
            "базовый адрес ядра",
            "dirección base del kernel",
            "العنوان الأساسي للنواة",
        ],
    ),
    (
        "n_product",
        [
            "product/image directory",
            "产品名",
            "nom du produit",
            "имя продукта",
            "nombre del producto",
            "اسم المنتج",
        ],
    ),
    (
        "n_sparse_limit",
        [
            "sparse piece size",
            "sparse 分片大小",
            "taille de fragment sparse",
            "размер части sparse",
            "tamaño de fragmento sparse",
            "حجم جزء sparse",
        ],
    ),
    (
        "n_var",
        [
            "variable name",
            "变量名",
            "nom de variable",
            "имя переменной",
            "nombre de variable",
            "اسم المتغير",
        ],
    ),
    (
        "n_partition",
        [
            "partition name",
            "分区名",
            "nom de partition",
            "имя раздела",
            "nombre de partición",
            "اسم القسم",
        ],
    ),
    (
        "n_image",
        [
            "image path",
            "镜像路径",
            "chemin de l'image",
            "путь к образу",
            "ruta de la imagen",
            "مسار الصورة",
        ],
    ),
    (
        "n_size",
        ["size", "大小", "taille", "размер", "tamaño", "الحجم"],
    ),
    (
        "n_action",
        ["action", "动作", "action", "действие", "acción", "الإجراء"],
    ),
    (
        "n_command",
        ["command", "命令", "commande", "команду", "comando", "الأمر"],
    ),
    (
        "n_file",
        [
            "file path",
            "文件路径",
            "chemin du fichier",
            "путь к файлу",
            "ruta del archivo",
            "مسار الملف",
        ],
    ),
    (
        "n_kernel",
        [
            "kernel image path",
            "内核镜像路径",
            "chemin de l'image noyau",
            "путь к образу ядра",
            "ruta de la imagen del kernel",
            "مسار صورة النواة",
        ],
    ),
    (
        "n_super_img",
        [
            "super image path",
            "super 镜像路径",
            "chemin de l'image super",
            "путь к образу super",
            "ruta de la imagen super",
            "مسار صورة super",
        ],
    ),
    (
        "n_gsi_img",
        [
            "GSI image path",
            "GSI 镜像路径",
            "chemin de l'image GSI",
            "путь к образу GSI",
            "ruta de la imagen GSI",
            "مسار صورة GSI",
        ],
    ),
    (
        "n_sig_file",
        [
            "signature file path",
            "签名文件路径",
            "chemin du fichier de signature",
            "путь к файлу подписи",
            "ruta del archivo de firma",
            "مسار ملف التوقيع",
        ],
    ),
    // ---- 运行期消息 ----
    (
        "erasing",
        [
            "Erasing {0}",
            "正在擦除 {0}",
            "Effacement de {0}",
            "Стирание {0}",
            "Borrando {0}",
            "جارٍ مسح {0}",
        ],
    ),
    (
        "read_file_failed",
        [
            "Failed to read file: {0}",
            "读取文件失败: {0}",
            "Échec de la lecture du fichier : {0}",
            "Не удалось прочитать файл: {0}",
            "Error al leer el archivo: {0}",
            "فشل قراءة الملف: {0}",
        ],
    ),
    (
        "read_kernel_failed",
        [
            "Failed to read kernel image: {0}",
            "读取内核镜像失败: {0}",
            "Échec de la lecture de l'image noyau : {0}",
            "Не удалось прочитать образ ядра: {0}",
            "Error al leer la imagen del kernel: {0}",
            "فشل قراءة صورة النواة: {0}",
        ],
    ),
    (
        "read_ramdisk_failed",
        [
            "Failed to read ramdisk: {0}",
            "读取 ramdisk 失败: {0}",
            "Échec de la lecture du ramdisk : {0}",
            "Не удалось прочитать ramdisk: {0}",
            "Error al leer el ramdisk: {0}",
            "فشل قراءة ramdisk: {0}",
        ],
    ),
    (
        "read_super_failed",
        [
            "Failed to read super image: {0}",
            "读取 super 镜像失败: {0}",
            "Échec de la lecture de l'image super : {0}",
            "Не удалось прочитать образ super: {0}",
            "Error al leer la imagen super: {0}",
            "فشل قراءة صورة super: {0}",
        ],
    ),
    (
        "read_gsi_failed",
        [
            "Failed to read GSI image: {0}",
            "读取 GSI 镜像失败: {0}",
            "Échec de la lecture de l'image GSI : {0}",
            "Не удалось прочитать образ GSI: {0}",
            "Error al leer la imagen GSI: {0}",
            "فشل قراءة صورة GSI: {0}",
        ],
    ),
    (
        "read_sig_failed",
        [
            "Failed to read signature file: {0}",
            "读取签名文件失败: {0}",
            "Échec de la lecture du fichier de signature : {0}",
            "Не удалось прочитать файл подписи: {0}",
            "Error al leer el archivo de firma: {0}",
            "فشل قراءة ملف التوقيع: {0}",
        ],
    ),
    (
        "sparse_limit_hint",
        [
            "Note: -S/--sparse-limit {0} received; this tool auto-splits by the device max-download-size, value ignored.",
            "提示: 已收到 -S/--sparse-limit {0}，本工具按设备 max-download-size 自动分片，忽略该值。",
            "Remarque : -S/--sparse-limit {0} reçu ; découpage automatique selon max-download-size, valeur ignorée.",
            "Примечание: получено -S/--sparse-limit {0}; инструмент делит по max-download-size устройства, значение игнорируется.",
            "Nota: se recibió -S/--sparse-limit {0}; la herramienta divide según max-download-size, valor ignorado.",
            "ملاحظة: تم استلام -S/--sparse-limit {0}؛ الأداة تقسّم تلقائيًا حسب max-download-size، تم تجاهل القيمة.",
        ],
    ),
    (
        "flash_no_image",
        [
            "flash without an image path requires {0:?} in the image directory (use -p/--product, or pass the image path explicitly)",
            "flash 省略镜像路径时需在镜像目录找到 {0:?}（用 -p/--product 指定目录，或显式给出镜像路径）",
            "flash sans chemin d'image nécessite {0:?} dans le répertoire d'images (utilisez -p/--product ou indiquez le chemin)",
            "flash без пути к образу требует {0:?} в каталоге образов (используйте -p/--product или укажите путь явно)",
            "flash sin ruta de imagen requiere {0:?} en el directorio de imágenes (use -p/--product o indique la ruta)",
            "flash بدون مسار صورة يتطلب {0:?} في دليل الصور (استخدم -p/--product أو حدد المسار صراحة)",
        ],
    ),
    (
        "cmdline_hint",
        [
            "Note: -c/--cmdline \"{0}\" received, but the cmdline inside the image takes precedence (image header is not rewritten).",
            "提示: 已收到 -c/--cmdline \"{0}\"，但镜像内的 cmdline 优先（本工具不重写镜像头）。",
            "Remarque : -c/--cmdline \"{0}\" reçu, mais la cmdline de l'image prévaut (l'en-tête n'est pas réécrit).",
            "Примечание: получено -c/--cmdline \"{0}\", но cmdline в образе имеет приоритет (заголовок образа не переписывается).",
            "Nota: se recibió -c/--cmdline \"{0}\", pero la cmdline de la imagen tiene prioridad (no se reescribe el encabezado).",
            "ملاحظة: تم استلام -c/--cmdline \"{0}\"، لكن cmdline داخل الصورة له الأولوية (لا يُعاد كتابة الترويسة).",
        ],
    ),
    (
        "base_hint",
        [
            "Note: -b/--base {0} received, but the base address inside the image takes precedence (image header is not rewritten).",
            "提示: 已收到 -b/--base {0}，但镜像内的基地址优先（本工具不重写镜像头）。",
            "Remarque : -b/--base {0} reçu, mais l'adresse de base de l'image prévaut (l'en-tête n'est pas réécrit).",
            "Примечание: получено -b/--base {0}, но базовый адрес в образе имеет приоритет (заголовок образа не переписывается).",
            "Nota: se recibió -b/--base {0}, pero la dirección base de la imagen tiene prioridad (no se reescribe el encabezado).",
            "ملاحظة: تم استلام -b/--base {0}، لكن العنوان الأساسي داخل الصورة له الأولوية (لا يُعاد كتابة الترويسة).",
        ],
    ),
    (
        "reboot_unknown",
        [
            "Warning: unknown reboot target '{0}'; the device will do a plain reboot (usually into the OS).",
            "警告: 未知重启目标 '{0}'，设备将按普通重启处理（通常会进入系统）。",
            "Avertissement : cible de redémarrage inconnue « {0} » ; redémarrage normal (généralement vers le système).",
            "Предупреждение: неизвестная цель перезагрузки '{0}'; будет обычная перезагрузка (обычно в систему).",
            "Advertencia: destino de reinicio desconocido '{0}'; se hará un reinicio normal (normalmente al sistema).",
            "تحذير: هدف إعادة تشغيل غير معروف '{0}'؛ ستتم إعادة تشغيل عادية (عادة إلى النظام).",
        ],
    ),
    (
        "reboot_valid_targets",
        [
            "      Valid targets: bootloader / recovery / fastboot / fastbootd (or empty for a plain reboot).",
            "      有效目标: bootloader / recovery / fastboot / fastbootd（或留空表示普通重启）。",
            "      Cibles valides : bootloader / recovery / fastboot / fastbootd (ou vide pour un redémarrage normal).",
            "      Допустимые цели: bootloader / recovery / fastboot / fastbootd (или пусто для обычной перезагрузки).",
            "      Destinos válidos: bootloader / recovery / fastboot / fastbootd (o vacío para reinicio normal).",
            "      الأهداف الصالحة: bootloader / recovery / fastboot / fastbootd (أو اتركه فارغًا لإعادة تشغيل عادية).",
        ],
    ),
    (
        "flashing_unknown",
        [
            "Unknown flashing action: {0} (expected unlock/lock/unlock_critical/lock_critical/get_unlock_ability)",
            "未知 flashing 动作: {0}（应为 unlock/lock/unlock_critical/lock_critical/get_unlock_ability）",
            "Action flashing inconnue : {0} (attendu : unlock/lock/unlock_critical/lock_critical/get_unlock_ability)",
            "Неизвестное действие flashing: {0} (ожидается unlock/lock/unlock_critical/lock_critical/get_unlock_ability)",
            "Acción flashing desconocida: {0} (esperado: unlock/lock/unlock_critical/lock_critical/get_unlock_ability)",
            "إجراء flashing غير معروف: {0} (المتوقع: unlock/lock/unlock_critical/lock_critical/get_unlock_ability)",
        ],
    ),
    (
        "snapshot_bad_action",
        [
            "snapshot-update action must be cancel or merge",
            "snapshot-update 动作必须是 cancel 或 merge",
            "L'action snapshot-update doit être cancel ou merge",
            "Действие snapshot-update должно быть cancel или merge",
            "La acción de snapshot-update debe ser cancel o merge",
            "يجب أن يكون إجراء snapshot-update إما cancel أو merge",
        ],
    ),
    (
        "signature_bad_size",
        [
            "signature must be 256 bytes (got {0} bytes)",
            "signature 必须是 256 字节（当前 {0} 字节）",
            "La signature doit faire 256 octets ({0} reçus)",
            "Подпись должна быть 256 байт (получено {0})",
            "La firma debe tener 256 bytes (se recibieron {0})",
            "يجب أن يكون التوقيع 256 بايت (تم استلام {0})",
        ],
    ),
    (
        "gsi_usage",
        [
            "gsi requires arguments: gsi wipe | gsi flash [<partition>] <img> | gsi <img>",
            "gsi 缺少参数：gsi wipe | gsi flash [<partition>] <img> | gsi <img>",
            "gsi nécessite des arguments : gsi wipe | gsi flash [<partition>] <img> | gsi <img>",
            "gsi требует аргументы: gsi wipe | gsi flash [<partition>] <img> | gsi <img>",
            "gsi requiere argumentos: gsi wipe | gsi flash [<partition>] <img> | gsi <img>",
            "يتطلب gsi وسائط: gsi wipe | gsi flash [<partition>] <img> | gsi <img>",
        ],
    ),
    (
        "local_create_failed",
        [
            "FAILED (local create {0:?}: {1})",
            "FAILED (本地创建 {0:?}: {1})",
            "FAILED (création locale {0:?} : {1})",
            "FAILED (локальное создание {0:?}: {1})",
            "FAILED (creación local {0:?}: {1})",
            "FAILED (إنشاء محلي {0:?}: {1})",
        ],
    ),
    (
        "wait_device",
        [
            "< waiting for any device >",
            "< 正在等待任意设备 >",
            "< en attente d'un appareil >",
            "< ожидание устройства >",
            "< esperando un dispositivo >",
            "< بانتظار أي جهاز >",
        ],
    ),
    (
        "no_device",
        [
            "no Fastboot device found",
            "未找到 Fastboot 设备",
            "aucun appareil Fastboot trouvé",
            "устройство Fastboot не найдено",
            "no se encontró ningún dispositivo Fastboot",
            "لم يتم العثور على جهاز Fastboot",
        ],
    ),
    (
        "no_device_serial",
        [
            "device with serial '{0}' not found",
            "未找到序列号为 '{0}' 的设备",
            "appareil avec le numéro de série « {0} » introuvable",
            "устройство с серийным номером '{0}' не найдено",
            "no se encontró el dispositivo con serie '{0}'",
            "لم يتم العثور على الجهاز بالرقم التسلسلي '{0}'",
        ],
    ),
    (
        "multiple_devices",
        [
            "multiple devices connected; specify one with -s <serial>",
            "检测到多台 Fastboot 设备，请用 -s <序列号> 指定",
            "plusieurs appareils détectés ; précisez-en un avec -s <numéro de série>",
            "обнаружено несколько устройств; укажите одно через -s <серийный номер>",
            "varios dispositivos detectados; especifique uno con -s <número de serie>",
            "تم اكتشاف عدة أجهزة؛ حدد جهازًا باستخدام -s <الرقم التسلسلي>",
        ],
    ),
    (
        "connect_failed",
        [
            "failed to connect to device: {0}",
            "连接设备失败: {0}",
            "échec de la connexion à l'appareil : {0}",
            "не удалось подключиться к устройству: {0}",
            "no se pudo conectar al dispositivo: {0}",
            "فشل الاتصال بالجهاز: {0}",
        ],
    ),
    (
        "devices_header_none",
        [
            "no Fastboot devices found",
            "未发现 Fastboot 设备",
            "aucun appareil Fastboot détecté",
            "устройства Fastboot не обнаружены",
            "no se detectaron dispositivos Fastboot",
            "لم يتم اكتشاف أجهزة Fastboot",
        ],
    ),
    (
        "device_ready",
        [
            "device ready",
            "设备已就绪",
            "appareil prêt",
            "устройство готово",
            "dispositivo listo",
            "الجهاز جاهز",
        ],
    ),
    (
        "device_gone",
        [
            "device disconnected",
            "设备已断开",
            "appareil déconnecté",
            "устройство отключено",
            "dispositivo desconectado",
            "تم فصل الجهاز",
        ],
    ),
    (
        "no_device_hint",
        [
            "no Fastboot device found (make sure the device is connected via USB and in Fastboot mode)",
            "未找到 Fastboot 设备（请确认设备已通过 USB 连接并处于 Fastboot 模式）",
            "aucun appareil Fastboot trouvé (vérifiez que l'appareil est connecté en USB et en mode Fastboot)",
            "устройство Fastboot не найдено (убедитесь, что устройство подключено по USB и в режиме Fastboot)",
            "no se encontró ningún dispositivo Fastboot (compruebe que esté conectado por USB y en modo Fastboot)",
            "لم يتم العثور على جهاز Fastboot (تأكد من توصيل الجهاز عبر USB وأنه في وضع Fastboot)",
        ],
    ),
    (
        "multiple_list",
        [
            "multiple Fastboot devices found:",
            "发现多个 Fastboot 设备:",
            "plusieurs appareils Fastboot détectés :",
            "обнаружено несколько Fastboot-устройств:",
            "varios dispositivos Fastboot detectados:",
            "تم اكتشاف عدة أجهزة Fastboot:",
        ],
    ),
    (
        "flashing_progress",
        [
            "Flashing {0}",
            "正在刷写 {0}",
            "Flashage de {0}",
            "Прошивка {0}",
            "Flasheando {0}",
            "جارٍ تفليش {0}",
        ],
    ),
    (
        "img_dir_missing",
        [
            "image directory does not exist: {0:?}",
            "镜像目录不存在: {0:?}",
            "le répertoire d'images n'existe pas : {0:?}",
            "каталог образов не существует: {0:?}",
            "el directorio de imágenes no existe: {0:?}",
            "دليل الصور غير موجود: {0:?}",
        ],
    ),
    (
        "product_mismatch",
        [
            "android-info.txt requires product {0:?}, but the device reports '{1}'",
            "android-info.txt 要求 product 为 {0:?}，设备实际是 '{1}'",
            "android-info.txt exige le produit {0:?}, l'appareil indique '{1}'",
            "android-info.txt требует продукт {0:?}, устройство сообщает '{1}'",
            "android-info.txt requiere el producto {0:?}, el dispositivo indica '{1}'",
            "يتطلب android-info.txt المنتج {0:?} لكن الجهاز يعرض '{1}'",
        ],
    ),
    (
        "read_named_image",
        [
            "failed to read {0} image: {1}",
            "读取 {0} 镜像失败: {1}",
            "échec de la lecture de l'image {0} : {1}",
            "не удалось прочитать образ {0}: {1}",
            "error al leer la imagen {0}: {1}",
            "فشل قراءة صورة {0}: {1}",
        ],
    ),
    (
        "vbmeta_flags",
        [
            "vbmeta flags modified (0x{0}): --disable-verity/--disable-verification",
            "vbmeta flags 已修改 (0x{0})：--disable-verity/--disable-verification",
            "flags vbmeta modifiés (0x{0}) : --disable-verity/--disable-verification",
            "флаги vbmeta изменены (0x{0}): --disable-verity/--disable-verification",
            "flags de vbmeta modificados (0x{0}): --disable-verity/--disable-verification",
            "تم تعديل أعلام vbmeta (0x{0}): --disable-verity/--disable-verification",
        ],
    ),
    (
        "format_userdata_failed",
        [
            "Warning: format userdata failed, skipped ({0})",
            "警告: format userdata 失败，跳过（{0}）",
            "Avertissement : échec de format userdata, ignoré ({0})",
            "Предупреждение: format userdata не удался, пропущено ({0})",
            "Advertencia: format userdata falló, omitido ({0})",
            "تحذير: فشل format userdata، تم التخطي ({0})",
        ],
    ),
    (
        "partition_not_exist",
        [
            "Warning: partition '{0}' does not exist, skipped ({1})",
            "警告: 分区 '{0}' 不存在，跳过（{1}）",
            "Avertissement : la partition '{0}' n'existe pas, ignorée ({1})",
            "Предупреждение: раздел '{0}' не существует, пропущен ({1})",
            "Advertencia: la partición '{0}' no existe, omitida ({1})",
            "تحذير: القسم '{0}' غير موجود، تم التخطي ({1})",
        ],
    ),
    (
        "size_not_number",
        [
            "partition size must be a number (bytes, 0x hex supported): {0}",
            "分区大小必须是数字（字节，支持 0x 十六进制）: {0}",
            "la taille de partition doit être un nombre (octets, hex 0x accepté) : {0}",
            "размер раздела должен быть числом (байты, поддерживается hex 0x): {0}",
            "el tamaño de partición debe ser un número (bytes, admite hex 0x): {0}",
            "يجب أن يكون حجم القسم رقمًا (بايت، يدعم hex بصيغة 0x): {0}",
        ],
    ),
    (
        "fastbootd_hint",
        [
            "Note: currently in bootloader mode (is-userspace:no); sending `reboot-fastboot`.\n      The device should switch to userspace fastbootd (18D1:4EE0) and re-enumerate; will wait for it.\n      If the device boots into Android instead, use `adb reboot fastboot`\n      (from within Android) to enter fastbootd.",
            "提示: 当前为 bootloader 模式(is-userspace:no)，即将发送 `reboot-fastboot`。\n      设备应切换为 userspace fastbootd(18D1:4EE0) 并重新枚举，工具将等待其出现。\n      若设备实际进了 Android 系统（未切换为 fastbootd），请改用\n      `adb reboot fastboot`（在 Android 系统内执行）进入 fastbootd。",
            "Remarque : mode bootloader actuel (is-userspace:no) ; envoi de `reboot-fastboot`.\n      L'appareil devrait passer en fastbootd (18D1:4EE0) et se ré-énumérer.\n      S'il démarre sous Android, utilisez `adb reboot fastboot` (depuis Android).",
            "Примечание: текущий режим bootloader (is-userspace:no); отправка `reboot-fastboot`.\n      Устройство должно перейти в fastbootd (18D1:4EE0) и переинициализироваться.\n      Если устройство загрузилось в Android, используйте `adb reboot fastboot` (из Android).",
            "Nota: actualmente en modo bootloader (is-userspace:no); enviando `reboot-fastboot`.\n      El dispositivo debería cambiar a fastbootd (18D1:4EE0) y reenumerarse.\n      Si arranca en Android, use `adb reboot fastboot` (desde Android).",
            "ملاحظة: الوضع الحالي bootloader (is-userspace:no)؛ سيتم إرسال `reboot-fastboot`.\n      يجب أن يتحول الجهاز إلى fastbootd (18D1:4EE0) ويعيد التعداد.\n      إذا أقلع الجهاز إلى Android، استخدم `adb reboot fastboot` (من داخل Android).",
        ],
    ),
    (
        "fastbootd_fail",
        [
            "The device rebooted but returned to the bootloader (same PID), not fastbootd (18D1:4EE0).\nThis bootloader cannot switch to userspace fastbootd via the fastboot protocol;\nto enter fastbootd, boot into Android first, then run `adb reboot fastboot`.\n(Still waiting — if the device enters fastbootd or reconnects, it will be detected.)",
            "设备已重启，但回到的是 bootloader(原 PID)，未进入 fastbootd(18D1:4EE0)。\n本机 bootloader 不支持从 fastboot 协议直接切换至 userspace fastbootd；\n若要进入 fastbootd，请先让设备进入 Android，再用 `adb reboot fastboot`。\n（继续等待——若设备已进入 fastbootd 或已重连，将自动识别并继续。）",
            "L'appareil a redémarré mais est revenu au bootloader (même PID), pas en fastbootd (18D1:4EE0).\nCe bootloader ne permet pas le passage en fastbootd via le protocole fastboot ;\npour entrer en fastbootd, démarrez sous Android puis `adb reboot fastboot`.\n(Attente continue — si l'appareil entre en fastbootd, il sera détecté.)",
            "Устройство перезагрузилось, но вернулось в bootloader (тот же PID), не в fastbootd (18D1:4EE0).\nЭтот bootloader не поддерживает переход в fastbootd по протоколу fastboot;\nдля входа в fastbootd загрузитесь в Android и выполните `adb reboot fastboot`.\n(Ожидание продолжается — при входе в fastbootd устройство будет обнаружено.)",
            "El dispositivo reinició pero volvió al bootloader (mismo PID), no a fastbootd (18D1:4EE0).\nEste bootloader no permite cambiar a fastbootd por el protocolo fastboot;\npara entrar a fastbootd, arranque en Android y use `adb reboot fastboot`.\n(Esperando — si el dispositivo entra a fastbootd, será detectado.)",
            "أعاد الجهاز التشغيل لكنه عاد إلى bootloader (نفس PID) وليس fastbootd (18D1:4EE0).\nهذا الـ bootloader لا يدعم التحول إلى fastbootd عبر بروتوكول fastboot؛\nللدخول إلى fastbootd، أقلع إلى Android أولًا ثم نفّذ `adb reboot fastboot`.\n(الانتظار مستمر — إذا دخل الجهاز وضع fastbootd سيتم اكتشافه تلقائيًا.)",
        ],
    ),
    (
        "wipe_start",
        [
            "Wiping userdata (format + erase metadata/md_udc/cache)...",
            "正在擦除用户数据（format userdata + erase metadata/md_udc/cache）...",
            "Effacement des données utilisateur (format + erase metadata/md_udc/cache)...",
            "Очистка данных пользователя (format + erase metadata/md_udc/cache)...",
            "Borrando datos de usuario (format + erase metadata/md_udc/cache)...",
            "جارٍ مسح بيانات المستخدم (format + erase metadata/md_udc/cache)...",
        ],
    ),
    (
        "n_option",
        ["option", "选项", "option", "параметр", "opción", "خيار"],
    ),
    (
        "n_version",
        ["version", "版本", "version", "версия", "versión", "إصدار"],
    ),
    (
        "n_date",
        [
            "date (YYYY-MM-DD)",
            "日期（YYYY-MM-DD）",
            "date (AAAA-MM-JJ)",
            "дата (ГГГГ-ММ-ДД)",
            "fecha (AAAA-MM-DD)",
            "التاريخ (YYYY-MM-DD)",
        ],
    ),
    (
        "n_address",
        ["address", "地址", "adresse", "адрес", "dirección", "عنوان"],
    ),
    (
        "n_zip",
        [
            "update.zip path",
            "update.zip 路径",
            "chemin update.zip",
            "путь update.zip",
            "ruta de update.zip",
            "مسار update.zip",
        ],
    ),
    (
        "fs_options_hint",
        [
            "note: --fs-options={0} only affects host-side image creation; this build creates a minimal image and does not apply fs features",
            "提示: --fs-options={0} 仅影响主机侧镜像创建；本工具生成最小镜像，不应用这些文件系统特性",
            "remarque : --fs-options={0} n'affecte que la création d'image côté hôte ; cette version crée une image minimale sans appliquer ces options",
            "примечание: --fs-options={0} влияет только на создание образа на хосте; эта сборка создаёт минимальный образ без этих возможностей",
            "nota: --fs-options={0} solo afecta la creación de imagen en el host; esta versión crea una imagen mínima sin aplicar esas opciones",
            "ملاحظة: --fs-options={0} يؤثر فقط على إنشاء الصورة على المضيف؛ هذا الإصدار ينشئ صورة دنيا دون تطبيق هذه الخيارات",
        ],
    ),
    (
        "update_payload_flash",
        [
            "Flashing {0} from payload ({1} bytes)...",
            "正在从 payload 刷写 {0}（{1} 字节）...",
            "Flash de {0} depuis le payload ({1} octets)...",
            "Прошивка {0} из payload ({1} байт)...",
            "Flasheando {0} desde payload ({1} bytes)...",
            "جارٍ وميض {0} من payload ({1} بايت)...",
        ],
    ),
];

/// 取消息模板（键缺失时返回空串，调用方应避免依赖缺失键）。
pub fn t(key: &str) -> &'static str {
    let idx = lang() as usize;
    for (k, texts) in MSGS {
        if *k == key {
            return texts[idx];
        }
    }
    ""
}

/// 模板替换 `{0}`/`{1}`... 后返回。
pub fn tr(key: &str, args: &[&str]) -> String {
    let mut s = t(key).to_string();
    for (i, a) in args.iter().enumerate() {
        s = s.replace(&format!("{{{i}}}"), a);
    }
    s
}

/// 当前语言下的完整帮助文本。
pub fn help() -> &'static str {
    match lang() {
        Lang::En => HELP_EN,
        Lang::ZhCn => HELP_ZH_CN,
        Lang::Fr => HELP_FR,
        Lang::Ru => HELP_RU,
        Lang::Es => HELP_ES,
        Lang::Ar => HELP_AR,
    }
}

const HELP_EN: &str = r#"fastboot-rs 0.1.0
A pure-Rust Fastboot tool (no external DLLs, Windows only)

Usage: fastboot-rs [OPTIONS] <COMMAND>

Commands:
  devices                               List connected Fastboot devices
  getvar <name>                         Read a device variable ('all' lists everything)
  flash <partition> [<image>]           Flash a partition (sparse images supported; if the
                                        image is omitted, <partition>.img is read from the
                                        image directory)
  flash:raw <partition> <kernel> [<ramdisk> [<second>]]
                                        Build a boot image (mkbootimg semantics) and flash it
  update <update.zip>                   Flash all partitions from an update.zip package
  wipe-super [<super_empty.img>]        Wipe the super partition (fastbootd)
  erase <partition>                     Erase a partition
  format[:<fs-type>[:<size>]] <partition>        Format a partition (minimal ext4/f2fs image)
  boot <kernel> [<ramdisk> [<second>]]             Download kernel to the device buffer and boot it
                                        (does not flash)
  stage <file>                          Download a file into the device buffer
  append <file>                         Alias of stage
  get_staged <file>                     Read the device buffer back into a local file
  upload <partition> [<file>]           Read a partition into a local file
                                        (default <partition>.img)
  fetch <partition> [<file>]            Alias of upload
  reboot [<mode>]                       Reboot (mode: bootloader/recovery/fastboot/fastbootd)
  reboot-bootloader                     Reboot into the bootloader
  reboot-recovery                       Reboot into recovery
  reboot-fastboot                       Reboot into fastbootd (userspace fastboot)
  continue                              Continue booting (leave fastboot mode)
  powerdown                             Power off the device
  set_active <slot>                     Set the active slot
  flashing <action>                     Lock/unlock the bootloader
                                        action: unlock | lock | unlock_critical |
                                                lock_critical | get_unlock_ability
  oem <cmd>                             Send an OEM command
  create-logical-partition <part> <size> Create a logical partition (inside super; size is
                                        aligned to erase-block-size)
  delete-logical-partition <partition>  Delete a logical partition (inside super)
  resize-logical-partition <partition> <size>
                                        Resize a logical partition (size accepts 0x hex)
  wait-for-device                       Wait for a Fastboot device (waits forever)
  wait-for-bootloader                   Wait for the device to enter the bootloader
  wait-for-fastboot / wait-for-fastbootd Wait for fastboot / fastbootd
  wait-for-recovery                     Wait for recovery mode
  wait-for-disconnect                   Wait for the device to disconnect from USB
  flashall                              Flash all partitions from the image directory
                                        (boot/system/vendor..., official order; directory
                                        from -p or $ANDROID_PRODUCT_OUT)
  update-super <super.img>              Download a super image and flash the super partition
  gsi wipe|flash [<partition>] <img>    Install/wipe a GSI (fastbootd mode)
  wipe [<partition>]                    Wipe user data (same as -w); with a partition, erases
                                        only that partition
  snapshot-update <cancel|merge>        Manage snapshot updates (fastbootd mode)
  signature <file>                      Install a 256-byte signature (for vbmeta signing)
  version                               Show version
  help                                  Show this help

Options:
  -s, --serial <SERIAL>   Device serial number (required when multiple devices are present)
      --slot <SLOT>       Restrict flash/erase to one slot (e.g. _a or _b)
  -c, --cmdline <CMDLINE> Kernel cmdline for boot (cmdline inside the image wins)
  -b, --base <BASE>       Kernel base address for boot (base inside the image wins)
  -p, --product <PRODUCT> Image directory for flashall (default $ANDROID_PRODUCT_OUT or cwd)
  -S, --sparse-limit <SIZE> Sparse piece size (currently auto-split by max-download-size)
      --set-active[=<SLOT>] Set the active slot before flashing (default a)
      --disable-verity      Disable verity when flashing vbmeta (AVB flags bit0)
      --disable-verification  Disable verification when flashing vbmeta (AVB flags bit1)
      --skip-reboot         Do not reboot after flashall
      --force               Accept unsafe operations (compatibility; no-op here)
      --skip-secondary      Do not flash secondary slots in flashall/update
      --fs-options=<OPTS>   Filesystem features for host-side image creation
      --dtb <DTB>           DTB for boot image header v2 (flash:raw)
      --page-size <BYTES>   Boot image page size (default 2048)
      --header-version <V>  Boot image header version (0/1/2/3/4)
      --os-version <A[.B[.C]]>  Boot image OS version
      --os-patch-level <YYYY-MM-DD>  Boot image security patch level
      --kernel-offset <ADDR>   Kernel load offset (default 0x00008000)
      --ramdisk-offset <ADDR>  Ramdisk load offset (default 0x01000000)
      --tags-offset <ADDR>     Tags load offset (default 0x00000100)
      --dtb-offset <ADDR>      DTB load offset (default 0x01100000)
      --unbuffered          Do not buffer output
      --language <LANG>     Output language: en-US (default), zh-CN, fr-FR, ru-RU, es-ES, ar-SA
  -v, --debug             Verbose/debug output (stderr only; protocol output unaffected)
  -w, --wipe              Wipe user data: format userdata + erase metadata +
                          erase md_udc + erase cache (standalone or before a subcommand)
  -h, --help              Show help
  -V, --version           Show version
"#;

const HELP_ZH_CN: &str = r#"fastboot-rs 0.1.0
纯 Rust 实现的 Fastboot 工具（无外部 DLL 依赖，Windows 专用）

Usage: fastboot-rs [OPTIONS] <COMMAND>

Commands:
  devices                               列出已连接的 Fastboot 设备
  getvar <name>                         获取设备变量（getvar all 列出全部）
  flash <partition> [<image>]           刷写分区（支持 sparse 镜像；省略镜像时从
                                        镜像目录读取 <partition>.img）
  flash:raw <partition> <kernel> [<ramdisk> [<second>]]
                                        按 mkbootimg 语义打包 boot 镜像并刷写
  update <update.zip>                   从 update.zip 整包刷写所有分区
  wipe-super [<super_empty.img>]        清空 super 动态分区（fastbootd）
  erase <partition>                     擦除分区
  format[:<fs-type>[:<size>]] <partition>        格式化分区（生成最小 ext4/f2fs 镜像）
  boot <kernel> [<ramdisk> [<second>]]             下载内核到设备 buffer 并启动（不刷写）
  stage <file>                          把文件下载到设备 buffer（不刷写/不启动）
  append <file>                         stage 的同义命令（下载到设备 buffer）
  get_staged <file>                     将设备 buffer 读回本地文件（stage 反向）
  upload <partition> [<file>]           读取分区内容到本地文件（默认 <partition>.img）
  fetch <partition> [<file>]            upload 的别名
  reboot [<mode>]                       重启（mode: bootloader/recovery/fastboot/fastbootd）
  reboot-bootloader                     重启到 bootloader
  reboot-recovery                       重启到 recovery
  reboot-fastboot                       重启到 fastbootd（用户空间 fastboot）
  continue                              继续启动（退出 fastboot 模式）
  powerdown                             关机
  set_active <slot>                     设置活跃槽位
  flashing <action>                     解锁/锁定 bootloader
                                        action: unlock | lock | unlock_critical |
                                                lock_critical | get_unlock_ability
  oem <cmd>                             发送 OEM 命令
  create-logical-partition <part> <size> 创建动态分区（super 内逻辑分区，size 对齐
                                        erase-block-size）
  delete-logical-partition <partition>  删除动态分区（super 内逻辑分区）
  resize-logical-partition <partition> <size>
                                        调整动态分区大小（size 支持 0x 十六进制）
  wait-for-device                       等待 Fastboot 设备在线（无限等待）
  wait-for-bootloader                   等待设备进入 bootloader（无限等待）
  wait-for-fastboot / wait-for-fastbootd 等待设备进入 fastboot/fastbootd（无限等待）
  wait-for-recovery                     等待设备进入 recovery（无限等待）
  wait-for-disconnect                   等待设备从 USB 断开（无限等待）
  flashall                              刷写镜像目录下全部分区（boot/system/vendor 等，
                                        按官方顺序；目录由 -p 或 $ANDROID_PRODUCT_OUT 指定）
  update-super <super.img>              下载 super 镜像并刷写 super 分区
  gsi wipe|flash [<partition>] <img>    安装/清理 GSI（fastbootd 模式）
  wipe [<partition>]                    擦除用户数据（等价 -w）；带分区则仅擦除该分区
  snapshot-update <cancel|merge>        管理 snapshot 更新（fastbootd 模式）
  signature <file>                      安装 256 字节签名（vbmeta 签名用）
  version                               显示版本
  help                                  显示本帮助

Options:
  -s, --serial <SERIAL>   指定设备序列号（多设备连接时必填）
      --slot <SLOT>       仅对指定槽位执行 flash/erase（如 _a 或 _b）
  -c, --cmdline <CMDLINE> boot 时附加内核命令行（镜像内嵌 cmdline 优先）
  -b, --base <BASE>       boot 时内核基地址（镜像内嵌基地址优先）
  -p, --product <PRODUCT> flashall 的镜像目录（默认 $ANDROID_PRODUCT_OUT 或当前目录）
  -S, --sparse-limit <SIZE> sparse 分片大小（当前按设备 max-download-size 自动分片）
      --set-active[=<SLOT>] 刷写前设置活跃槽位（默认 a）
      --disable-verity      刷写 vbmeta 时禁用 verity（改写 AVB flags bit0）
      --disable-verification 刷写 vbmeta 时禁用 verification（改写 AVB flags bit1）
      --skip-reboot         flashall 结束后不自动 reboot
      --force               Accept unsafe operations (compatibility; no-op here)
      --skip-secondary      Do not flash secondary slots in flashall/update
      --fs-options=<OPTS>   Filesystem features for host-side image creation
      --dtb <DTB>           DTB for boot image header v2 (flash:raw)
      --page-size <BYTES>   Boot image page size (default 2048)
      --header-version <V>  Boot image header version (0/1/2/3/4)
      --os-version <A[.B[.C]]>  Boot image OS version
      --os-patch-level <YYYY-MM-DD>  Boot image security patch level
      --kernel-offset <ADDR>   Kernel load offset (default 0x00008000)
      --ramdisk-offset <ADDR>  Ramdisk load offset (default 0x01000000)
      --tags-offset <ADDR>     Tags load offset (default 0x00000100)
      --dtb-offset <ADDR>      DTB load offset (default 0x01100000)
      --unbuffered          Do not buffer output
      --language <LANG>     输出语言：en-US（默认）、zh-CN、fr-FR、ru-RU、es-ES、ar-SA
  -v, --debug             详细/调试输出（仅 stderr，不影响协议输出）
  -w, --wipe              擦除用户数据：format userdata + erase metadata +
                          erase md_udc + erase cache（可单独使用，或置于子命令前）
  -h, --help              显示帮助
  -V, --version           显示版本
"#;

const HELP_FR: &str = r#"fastboot-rs 0.1.0
Outil Fastboot en Rust pur (aucune DLL externe, Windows uniquement)

Usage : fastboot-rs [OPTIONS] <COMMANDE>

Commandes :
  devices                               Liste les appareils Fastboot connectés
  getvar <name>                         Lit une variable de l'appareil ('all' pour tout lister)
  flash <partition> [<image>]           Flashe une partition (images sparse prises en charge ;
                                        si l'image est omise, <partition>.img est lu depuis
                                        le répertoire d'images)
  flash:raw <partition> <kernel> [<ramdisk> [<second>]]
                                        Construit une image boot (mkbootimg) et la flashe
  update <update.zip>                   Flashe toutes les partitions d'un update.zip
  wipe-super [<super_empty.img>]        Efface la partition super (fastbootd)
  erase <partition>                     Efface une partition
  format[:<fs-type>[:<size>]] <partition>        Formate une partition (image ext4/f2fs minimale)
  boot <kernel> [<ramdisk> [<second>]]             Télécharge le noyau dans le tampon et démarre
                                        (sans flashage)
  stage <file>                          Télécharge un fichier dans le tampon de l'appareil
  append <file>                         Alias de stage
  get_staged <file>                     Relit le tampon de l'appareil vers un fichier local
  upload <partition> [<file>]           Lit une partition vers un fichier local
                                        (par défaut <partition>.img)
  fetch <partition> [<file>]            Alias de upload
  reboot [<mode>]                       Redémarre (mode : bootloader/recovery/fastboot/fastbootd)
  reboot-bootloader                     Redémarre dans le bootloader
  reboot-recovery                       Redémarre en recovery
  reboot-fastboot                       Redémarre en fastbootd (fastboot espace utilisateur)
  continue                              Poursuit le démarrage (quitte le mode fastboot)
  powerdown                             Éteint l'appareil
  set_active <slot>                     Définit le slot actif
  flashing <action>                     Verrouille/déverrouille le bootloader
                                        action : unlock | lock | unlock_critical |
                                                 lock_critical | get_unlock_ability
  oem <cmd>                             Envoie une commande OEM
  create-logical-partition <part> <size> Crée une partition logique (dans super ; taille
                                        alignée sur erase-block-size)
  delete-logical-partition <partition>  Supprime une partition logique (dans super)
  resize-logical-partition <partition> <size>
                                        Redimensionne une partition logique (taille hex 0x ok)
  wait-for-device                       Attend un appareil Fastboot (sans limite)
  wait-for-bootloader                   Attend l'entrée en bootloader
  wait-for-fastboot / wait-for-fastbootd Attend fastboot / fastbootd
  wait-for-recovery                     Attend le mode recovery
  wait-for-disconnect                   Attend la déconnexion USB de l'appareil
  flashall                              Flashe toutes les partitions du répertoire d'images
                                        (boot/system/vendor..., ordre officiel ; répertoire
                                        via -p ou $ANDROID_PRODUCT_OUT)
  update-super <super.img>              Télécharge une image super et flashe la partition super
  gsi wipe|flash [<partition>] <img>    Installe/nettoie un GSI (mode fastbootd)
  wipe [<partition>]                    Efface les données utilisateur (équivaut à -w) ; avec
                                        une partition, n'efface que celle-ci
  snapshot-update <cancel|merge>        Gère les mises à jour snapshot (mode fastbootd)
  signature <file>                      Installe une signature de 256 octets (pour vbmeta)
  version                               Affiche la version
  help                                  Affiche cette aide

Options :
  -s, --serial <SERIAL>   Numéro de série de l'appareil (requis si plusieurs appareils)
      --slot <SLOT>       Limite flash/erase à un slot (ex. _a ou _b)
  -c, --cmdline <CMDLINE> Cmdline noyau pour boot (celle de l'image prévaut)
  -b, --base <BASE>       Adresse de base du noyau pour boot (celle de l'image prévaut)
  -p, --product <PRODUCT> Répertoire d'images pour flashall (défaut $ANDROID_PRODUCT_OUT ou cwd)
  -S, --sparse-limit <SIZE> Taille des fragments sparse (découpage auto par max-download-size)
      --set-active[=<SLOT>] Définit le slot actif avant flashage (défaut a)
      --disable-verity      Désactive verity lors du flashage de vbmeta (bit0 des flags AVB)
      --disable-verification  Désactive verification lors du flashage de vbmeta (bit1 AVB)
      --skip-reboot         Ne pas redémarrer après flashall
      --force               Accept unsafe operations (compatibility; no-op here)
      --skip-secondary      Do not flash secondary slots in flashall/update
      --fs-options=<OPTS>   Filesystem features for host-side image creation
      --dtb <DTB>           DTB for boot image header v2 (flash:raw)
      --page-size <BYTES>   Boot image page size (default 2048)
      --header-version <V>  Boot image header version (0/1/2/3/4)
      --os-version <A[.B[.C]]>  Boot image OS version
      --os-patch-level <YYYY-MM-DD>  Boot image security patch level
      --kernel-offset <ADDR>   Kernel load offset (default 0x00008000)
      --ramdisk-offset <ADDR>  Ramdisk load offset (default 0x01000000)
      --tags-offset <ADDR>     Tags load offset (default 0x00000100)
      --dtb-offset <ADDR>      DTB load offset (default 0x01100000)
      --unbuffered          Do not buffer output
      --language <LANG>     Langue de sortie : en-US (défaut), zh-CN, fr-FR, ru-RU, es-ES, ar-SA
  -v, --debug             Sortie détaillée/débogage (stderr uniquement)
  -w, --wipe              Efface les données utilisateur : format userdata + erase metadata +
                          erase md_udc + erase cache (seul ou avant une sous-commande)
  -h, --help              Affiche l'aide
  -V, --version           Affiche la version
"#;

const HELP_RU: &str = r#"fastboot-rs 0.1.0
Инструмент Fastboot на чистом Rust (без внешних DLL, только Windows)

Использование: fastboot-rs [ОПЦИИ] <КОМАНДА>

Команды:
  devices                               Список подключённых Fastboot-устройств
  getvar <name>                         Чтение переменной устройства ('all' — все)
  flash <partition> [<image>]           Прошить раздел (поддержка sparse; если образ не
                                        указан, читается <partition>.img из каталога образов)
  flash:raw <partition> <kernel> [<ramdisk> [<second>]]
                                        Собрать boot-образ (mkbootimg) и прошить его
  update <update.zip>                   Прошить все разделы из update.zip
  wipe-super [<super_empty.img>]        Очистить раздел super (fastbootd)
  erase <partition>                     Стереть раздел
  format[:<fs-type>[:<size>]] <partition>        Форматировать раздел (минимальный образ ext4/f2fs)
  boot <kernel> [<ramdisk> [<second>]]             Загрузить ядро в буфер устройства и запустить
                                        (без прошивки)
  stage <file>                          Загрузить файл в буфер устройства
  append <file>                         Синоним stage
  get_staged <file>                     Считать буфер устройства в локальный файл
  upload <partition> [<file>]           Считать раздел в локальный файл
                                        (по умолчанию <partition>.img)
  fetch <partition> [<file>]            Синоним upload
  reboot [<mode>]                       Перезагрузка (режим: bootloader/recovery/fastboot/fastbootd)
  reboot-bootloader                     Перезагрузка в bootloader
  reboot-recovery                       Перезагрузка в recovery
  reboot-fastboot                       Перезагрузка в fastbootd (fastboot пользователя)
  continue                              Продолжить загрузку (выйти из режима fastboot)
  powerdown                             Выключить устройство
  set_active <slot>                     Установить активный слот
  flashing <action>                     Блокировка/разблокировка bootloader
                                        действие: unlock | lock | unlock_critical |
                                                  lock_critical | get_unlock_ability
  oem <cmd>                             Отправить OEM-команду
  create-logical-partition <part> <size> Создать логический раздел (внутри super; размер
                                        выравнивается по erase-block-size)
  delete-logical-partition <partition>  Удалить логический раздел (внутри super)
  resize-logical-partition <partition> <size>
                                        Изменить размер логического раздела (hex 0x ok)
  wait-for-device                       Ждать Fastboot-устройство (бесконечно)
  wait-for-bootloader                   Ждать входа в bootloader
  wait-for-fastboot / wait-for-fastbootd Ждать fastboot / fastbootd
  wait-for-recovery                     Ждать режим recovery
  wait-for-disconnect                   Ждать отключения устройства от USB
  flashall                              Прошить все разделы из каталога образов
                                        (boot/system/vendor..., официальный порядок;
                                        каталог из -p или $ANDROID_PRODUCT_OUT)
  update-super <super.img>              Загрузить образ super и прошить раздел super
  gsi wipe|flash [<partition>] <img>    Установить/удалить GSI (режим fastbootd)
  wipe [<partition>]                    Стереть данные пользователя (как -w); с разделом —
                                        стереть только его
  snapshot-update <cancel|merge>        Управление snapshot-обновлениями (режим fastbootd)
  signature <file>                      Установить подпись 256 байт (для подписи vbmeta)
  version                               Показать версию
  help                                  Показать эту справку

Опции:
  -s, --serial <SERIAL>   Серийный номер устройства (обязателен при нескольких устройствах)
      --slot <SLOT>       Ограничить flash/erase одним слотом (напр. _a или _b)
  -c, --cmdline <CMDLINE> Cmdline ядра для boot (приоритет у cmdline в образе)
  -b, --base <BASE>       Базовый адрес ядра для boot (приоритет у адреса в образе)
  -p, --product <PRODUCT> Каталог образов для flashall (по умолчанию $ANDROID_PRODUCT_OUT или cwd)
  -S, --sparse-limit <SIZE> Размер части sparse (сейчас делится по max-download-size)
      --set-active[=<SLOT>] Установить активный слот перед прошивкой (по умолчанию a)
      --disable-verity      Отключить verity при прошивке vbmeta (бит0 флагов AVB)
      --disable-verification  Отключить verification при прошивке vbmeta (бит1 AVB)
      --skip-reboot         Не перезагружать после flashall
      --force               Accept unsafe operations (compatibility; no-op here)
      --skip-secondary      Do not flash secondary slots in flashall/update
      --fs-options=<OPTS>   Filesystem features for host-side image creation
      --dtb <DTB>           DTB for boot image header v2 (flash:raw)
      --page-size <BYTES>   Boot image page size (default 2048)
      --header-version <V>  Boot image header version (0/1/2/3/4)
      --os-version <A[.B[.C]]>  Boot image OS version
      --os-patch-level <YYYY-MM-DD>  Boot image security patch level
      --kernel-offset <ADDR>   Kernel load offset (default 0x00008000)
      --ramdisk-offset <ADDR>  Ramdisk load offset (default 0x01000000)
      --tags-offset <ADDR>     Tags load offset (default 0x00000100)
      --dtb-offset <ADDR>      DTB load offset (default 0x01100000)
      --unbuffered          Do not buffer output
      --language <LANG>     Язык вывода: en-US (по умолчанию), zh-CN, fr-FR, ru-RU, es-ES, ar-SA
  -v, --debug             Подробный/отладочный вывод (только stderr)
  -w, --wipe              Стереть данные пользователя: format userdata + erase metadata +
                          erase md_udc + erase cache (отдельно или перед подкомандой)
  -h, --help              Показать справку
  -V, --version           Показать версию
"#;

const HELP_ES: &str = r#"fastboot-rs 0.1.0
Herramienta Fastboot en Rust puro (sin DLL externas, solo Windows)

Uso: fastboot-rs [OPCIONES] <COMANDO>

Comandos:
  devices                               Lista los dispositivos Fastboot conectados
  getvar <name>                         Lee una variable del dispositivo ('all' las lista todas)
  flash <partition> [<image>]           Flashea una partición (admite sparse; si se omite la
                                        imagen, se lee <partition>.img del directorio de imágenes)
  flash:raw <partition> <kernel> [<ramdisk> [<second>]]
                                        Construye una imagen boot (mkbootimg) y la flashea
  update <update.zip>                   Flashea todas las particiones de un update.zip
  wipe-super [<super_empty.img>]        Borra la partición super (fastbootd)
  erase <partition>                     Borra una partición
  format[:<fs-type>[:<size>]] <partition>        Formatea una partición (imagen ext4/f2fs mínima)
  boot <kernel> [<ramdisk> [<second>]]             Descarga el kernel al buffer del dispositivo y arranca
                                        (sin flashear)
  stage <file>                          Descarga un archivo al buffer del dispositivo
  append <file>                         Alias de stage
  get_staged <file>                     Lee el buffer del dispositivo a un archivo local
  upload <partition> [<file>]           Lee una partición a un archivo local
                                        (por defecto <partition>.img)
  fetch <partition> [<file>]            Alias de upload
  reboot [<mode>]                       Reinicia (modo: bootloader/recovery/fastboot/fastbootd)
  reboot-bootloader                     Reinicia al bootloader
  reboot-recovery                       Reinicia a recovery
  reboot-fastboot                       Reinicia a fastbootd (fastboot de espacio de usuario)
  continue                              Continúa el arranque (sale del modo fastboot)
  powerdown                             Apaga el dispositivo
  set_active <slot>                     Establece la ranura activa
  flashing <action>                     Bloquea/desbloquea el bootloader
                                        acción: unlock | lock | unlock_critical |
                                                lock_critical | get_unlock_ability
  oem <cmd>                             Envía un comando OEM
  create-logical-partition <part> <size> Crea una partición lógica (dentro de super; tamaño
                                        alineado a erase-block-size)
  delete-logical-partition <partition>  Elimina una partición lógica (dentro de super)
  resize-logical-partition <partition> <size>
                                        Redimensiona una partición lógica (acepta hex 0x)
  wait-for-device                       Espera un dispositivo Fastboot (indefinidamente)
  wait-for-bootloader                   Espera a que el dispositivo entre al bootloader
  wait-for-fastboot / wait-for-fastbootd Espera fastboot / fastbootd
  wait-for-recovery                     Espera el modo recovery
  wait-for-disconnect                   Espera a que el dispositivo se desconecte del USB
  flashall                              Flashea todas las particiones del directorio de imágenes
                                        (boot/system/vendor..., orden oficial; directorio
                                        con -p o $ANDROID_PRODUCT_OUT)
  update-super <super.img>              Descarga una imagen super y flashea la partición super
  gsi wipe|flash [<partition>] <img>    Instala/limpia un GSI (modo fastbootd)
  wipe [<partition>]                    Borra datos de usuario (igual que -w); con partición,
                                        borra solo esa partición
  snapshot-update <cancel|merge>        Gestiona actualizaciones snapshot (modo fastbootd)
  signature <file>                      Instala una firma de 256 bytes (para firmar vbmeta)
  version                               Muestra la versión
  help                                  Muestra esta ayuda

Opciones:
  -s, --serial <SERIAL>   Número de serie del dispositivo (obligatorio con varios dispositivos)
      --slot <SLOT>       Limita flash/erase a una ranura (p. ej. _a o _b)
  -c, --cmdline <CMDLINE> Cmdline del kernel para boot (prevalece la de la imagen)
  -b, --base <BASE>       Dirección base del kernel para boot (prevalece la de la imagen)
  -p, --product <PRODUCT> Directorio de imágenes para flashall (defecto $ANDROID_PRODUCT_OUT o cwd)
  -S, --sparse-limit <SIZE> Tamaño de fragmento sparse (división automática por max-download-size)
      --set-active[=<SLOT>] Establece la ranura activa antes de flashear (por defecto a)
      --disable-verity      Desactiva verity al flashear vbmeta (bit0 de flags AVB)
      --disable-verification  Desactiva verification al flashear vbmeta (bit1 AVB)
      --skip-reboot         No reiniciar tras flashall
      --force               Accept unsafe operations (compatibility; no-op here)
      --skip-secondary      Do not flash secondary slots in flashall/update
      --fs-options=<OPTS>   Filesystem features for host-side image creation
      --dtb <DTB>           DTB for boot image header v2 (flash:raw)
      --page-size <BYTES>   Boot image page size (default 2048)
      --header-version <V>  Boot image header version (0/1/2/3/4)
      --os-version <A[.B[.C]]>  Boot image OS version
      --os-patch-level <YYYY-MM-DD>  Boot image security patch level
      --kernel-offset <ADDR>   Kernel load offset (default 0x00008000)
      --ramdisk-offset <ADDR>  Ramdisk load offset (default 0x01000000)
      --tags-offset <ADDR>     Tags load offset (default 0x00000100)
      --dtb-offset <ADDR>      DTB load offset (default 0x01100000)
      --unbuffered          Do not buffer output
      --language <LANG>     Idioma de salida: en-US (por defecto), zh-CN, fr-FR, ru-RU, es-ES, ar-SA
  -v, --debug             Salida detallada/depuración (solo stderr)
  -w, --wipe              Borra datos de usuario: format userdata + erase metadata +
                          erase md_udc + erase cache (solo o antes de un subcomando)
  -h, --help              Muestra la ayuda
  -V, --version           Muestra la versión
"#;

const HELP_AR: &str = r#"fastboot-rs 0.1.0
أداة Fastboot مكتوبة بلغة Rust خالصة (بدون مكتبات DLL خارجية، لنظام Windows فقط)

الاستخدام: fastboot-rs [خيارات] <أمر>

الأوامر:
  devices                               عرض أجهزة Fastboot المتصلة
  getvar <name>                         قراءة متغير من الجهاز ('all' لعرض الكل)
  flash <partition> [<image>]           تفليش قسم (يدعم صور sparse؛ عند حذف الصورة تُقرأ
                                        <partition>.img من دليل الصور)
  flash:raw <partition> <kernel> [<ramdisk> [<second>]]
                                        بناء صورة boot (بأسلوب mkbootimg) ووميضها
  update <update.zip>                   وميض جميع الأقسام من حزمة update.zip
  wipe-super [<super_empty.img>]        مسح قسم super (fastbootd)
  erase <partition>                     مسح قسم
  format[:<fs-type>[:<size>]] <partition>        تهيئة قسم (صورة ext4/f2fs دنيا)
  boot <kernel> [<ramdisk> [<second>]]             تنزيل النواة إلى مخزن الجهاز والإقلاع (بدون تفليش)
  stage <file>                          تنزيل ملف إلى مخزن الجهاز
  append <file>                         مرادف للأمر stage
  get_staged <file>                     قراءة مخزن الجهاز إلى ملف محلي
  upload <partition> [<file>]           قراءة قسم إلى ملف محلي (الافتراضي <partition>.img)
  fetch <partition> [<file>]            مرادف للأمر upload
  reboot [<mode>]                       إعادة التشغيل (الوضع: bootloader/recovery/fastboot/fastbootd)
  reboot-bootloader                     إعادة التشغيل إلى bootloader
  reboot-recovery                       إعادة التشغيل إلى recovery
  reboot-fastboot                       إعادة التشغيل إلى fastbootd (fastboot مساحة المستخدم)
  continue                              متابعة الإقلاع (مغادرة وضع fastboot)
  powerdown                             إيقاف تشغيل الجهاز
  set_active <slot>                     تعيين الخانة النشطة
  flashing <action>                     قفل/فتح bootloader
                                        الإجراء: unlock | lock | unlock_critical |
                                                 lock_critical | get_unlock_ability
  oem <cmd>                             إرسال أمر OEM
  create-logical-partition <part> <size> إنشاء قسم منطقي (داخل super؛ الحجم محاذاةً مع
                                        erase-block-size)
  delete-logical-partition <partition>  حذف قسم منطقي (داخل super)
  resize-logical-partition <partition> <size>
                                        تغيير حجم قسم منطقي (يقبل hex بصيغة 0x)
  wait-for-device                       انتظار جهاز Fastboot (بلا حد زمني)
  wait-for-bootloader                   انتظار دخول الجهاز إلى bootloader
  wait-for-fastboot / wait-for-fastbootd انتظار fastboot / fastbootd
  wait-for-recovery                     انتظار وضع recovery
  wait-for-disconnect                   انتظار فصل الجهاز عن USB
  flashall                              تفليش كل الأقسام من دليل الصور (boot/system/vendor...
                                        بالترتيب الرسمي؛ الدليل عبر -p أو $ANDROID_PRODUCT_OUT)
  update-super <super.img>              تنزيل صورة super وتفليش قسم super
  gsi wipe|flash [<partition>] <img>    تثبيت/مسح GSI (وضع fastbootd)
  wipe [<partition>]                    مسح بيانات المستخدم (مثل -w)؛ مع قسم يمسح ذلك القسم فقط
  snapshot-update <cancel|merge>        إدارة تحديثات snapshot (وضع fastbootd)
  signature <file>                      تثبيت توقيع 256 بايت (لتوقيع vbmeta)
  version                               عرض الإصدار
  help                                  عرض هذه المساعدة

الخيارات:
  -s, --serial <SERIAL>   الرقم التسلسلي للجهاز (مطلوب عند وجود عدة أجهزة)
      --slot <SLOT>       تقييد flash/erase بخانة واحدة (مثل _a أو _b)
  -c, --cmdline <CMDLINE> سطر أوامر النواة للإقلاع (الأولوية لما داخل الصورة)
  -b, --base <BASE>       العنوان الأساسي للنواة للإقلاع (الأولوية لما داخل الصورة)
  -p, --product <PRODUCT> دليل الصور لأمر flashall (الافتراضي $ANDROID_PRODUCT_OUT أو الدليل الحالي)
  -S, --sparse-limit <SIZE> حجم جزء sparse (يُقسَّم تلقائيًا حسب max-download-size)
      --set-active[=<SLOT>] تعيين الخانة النشطة قبل التفليش (الافتراضي a)
      --disable-verity      تعطيل verity عند تفليش vbmeta (البت 0 من أعلام AVB)
      --disable-verification  تعطيل verification عند تفليش vbmeta (البت 1 من أعلام AVB)
      --skip-reboot         عدم إعادة التشغيل بعد flashall
      --force               Accept unsafe operations (compatibility; no-op here)
      --skip-secondary      Do not flash secondary slots in flashall/update
      --fs-options=<OPTS>   Filesystem features for host-side image creation
      --dtb <DTB>           DTB for boot image header v2 (flash:raw)
      --page-size <BYTES>   Boot image page size (default 2048)
      --header-version <V>  Boot image header version (0/1/2/3/4)
      --os-version <A[.B[.C]]>  Boot image OS version
      --os-patch-level <YYYY-MM-DD>  Boot image security patch level
      --kernel-offset <ADDR>   Kernel load offset (default 0x00008000)
      --ramdisk-offset <ADDR>  Ramdisk load offset (default 0x01000000)
      --tags-offset <ADDR>     Tags load offset (default 0x00000100)
      --dtb-offset <ADDR>      DTB load offset (default 0x01100000)
      --unbuffered          Do not buffer output
      --language <LANG>     لغة الإخراج: en-US (افتراضي)، zh-CN، fr-FR، ru-RU، es-ES، ar-SA
  -v, --debug             إخراج مفصّل/تصحيحي (على stderr فقط)
  -w, --wipe              مسح بيانات المستخدم: format userdata + erase metadata +
                          erase md_udc + erase cache (منفردًا أو قبل أمر فرعي)
  -h, --help              عرض المساعدة
  -V, --version           عرض الإصدار
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_aliases() {
        assert_eq!(parse("en"), Some(Lang::En));
        assert_eq!(parse("en-US"), Some(Lang::En));
        assert_eq!(parse("zh-CN"), Some(Lang::ZhCn));
        assert_eq!(parse("zh_CN"), Some(Lang::ZhCn));
        assert_eq!(parse("fr"), Some(Lang::Fr));
        assert_eq!(parse("FR-fr"), Some(Lang::Fr));
        assert_eq!(parse("ru-RU"), Some(Lang::Ru));
        assert_eq!(parse("es"), Some(Lang::Es));
        assert_eq!(parse("ar-SA"), Some(Lang::Ar));
        assert_eq!(parse("zh-TW"), None); // 繁体不支持
        assert_eq!(parse("de"), None);
    }

    #[test]
    fn extract_language_flag_anywhere() {
        set(Lang::En);
        let args = vec![
            "help".to_string(),
            "--language".to_string(),
            "zh-CN".to_string(),
        ];
        let rest = extract_from_args(args);
        assert_eq!(rest, vec!["help".to_string()]);
        assert_eq!(lang(), Lang::ZhCn);
        set(Lang::En);
    }

    #[test]
    fn tr_substitutes_placeholders() {
        set(Lang::En);
        assert_eq!(tr("unknown_command", &["foo"]), "Unknown command: foo");
        set(Lang::ZhCn);
        assert_eq!(tr("unknown_command", &["foo"]), "未知命令: foo");
        set(Lang::En);
    }

    #[test]
    fn help_available_in_all_languages() {
        for l in [Lang::En, Lang::ZhCn, Lang::Fr, Lang::Ru, Lang::Es, Lang::Ar] {
            set(l);
            assert!(help().contains("fastboot-rs"));
            assert!(help().contains("--language"));
        }
        set(Lang::En);
    }
}
