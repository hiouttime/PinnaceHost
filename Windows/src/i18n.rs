//! The panel's words in the languages the Mac host speaks, its own translations where the two say the same, following
//! the language Windows shows itself in.

use std::sync::OnceLock;

use windows::Win32::Globalization::GetUserDefaultUILanguage;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Language {
    English,
    SimplifiedChinese,
    TraditionalChinese,
    Japanese,
    Russian,
    Turkish,
}

impl Language {
    /// The language of a Windows language ID: its primary language in the low ten bits, its region above.
    fn of(id: u16) -> Self {
        match (id & 0x3ff, id) {
            // Taiwan, Hong Kong and Macao write Traditional Chinese; the rest Simplified.
            (0x04, 0x0404 | 0x0c04 | 0x1404 | 0x7c04) => Language::TraditionalChinese,
            (0x04, _) => Language::SimplifiedChinese,
            (0x11, _) => Language::Japanese,
            (0x19, _) => Language::Russian,
            (0x1f, _) => Language::Turkish,
            _ => Language::English,
        }
    }

    fn column(self) -> usize {
        self as usize
    }
}

pub fn language() -> Language {
    static LANGUAGE: OnceLock<Language> = OnceLock::new();
    // SAFETY: a plain query.
    *LANGUAGE.get_or_init(|| Language::of(unsafe { GetUserDefaultUILanguage() }))
}

macro_rules! texts {
    ($($key:ident => [$en:expr, $hans:expr, $hant:expr, $ja:expr, $ru:expr, $tr:expr],)*) => {
        #[derive(Clone, Copy, Debug)]
        pub enum T { $($key,)* }

        /// `key` in the language Windows shows itself in. A `{}` in it stands for what `tf` fills in.
        pub fn t(key: T) -> &'static str {
            let row: [&'static str; 6] = match key { $(T::$key => [$en, $hans, $hant, $ja, $ru, $tr],)* };
            row[language().column()]
        }
    };
}

/// `key` with `value` in place of its `{}`.
pub fn tf(key: T, value: impl std::fmt::Display) -> String {
    t(key).replacen("{}", &value.to_string(), 1)
}

texts! {
    TabConnections => ["Connections", "连接", "連線", "接続", "Подключения", "Bağlantılar"],
    TabDevices => ["Devices", "设备", "裝置", "デバイス", "Устройства", "Cihazlar"],
    TabSettings => ["Settings", "设置", "設定", "設定", "Настройки", "Ayarlar"],
    StatusError => ["Error", "异常", "異常", "エラー", "Ошибка", "Hata"],
    RunningOnPort => [
        "Running · Listening on port {}",
        "运行正常 · 监听端口 {}",
        "運作正常 · 監聽通訊埠 {}",
        "正常に動作中・ポート {} で待ち受け中",
        "Работает · ожидание на порту {}",
        "Çalışıyor · Port {} dinleniyor"
    ],
    LocalNetwork => ["Local Network", "局域网", "區域網路", "ローカルネットワーク", "Локальная сеть", "Yerel Ağ"],
    NoLocalNetwork => [
        "Not connected to a local network",
        "未连接到局域网",
        "未連線到區域網路",
        "ローカルネットワークに接続されていません",
        "Нет подключения к локальной сети",
        "Yerel ağa bağlı değil"
    ],
    ShowingThisPc => ["Showing This PC", "正在查看本机", "正在檢視本機", "この PC を表示中", "Показывают этот ПК", "Bu PC’yi Gösterenler"],
    NobodyShowing => [
        "No device is showing this PC",
        "暂无设备在查看本机",
        "目前沒有裝置在檢視本機",
        "この PC を表示しているデバイスはありません",
        "Ни одно устройство не показывает этот ПК",
        "Bu PC’yi gösteren cihaz yok"
    ],
    Operating => ["Operating", "正在操作", "正在操作", "操作中", "Управляет", "Kontrol ediyor"],
    Watching => ["Watching", "仅观看", "僅檢視", "表示のみ", "Только просмотр", "İzliyor"],
    General => ["General", "通用", "一般", "一般", "Основные", "Genel"],
    OpenAtLogin => ["Open at Sign-in", "登录时打开", "登入時打開", "サインイン時に開く", "Открывать при входе", "Oturum Açınca Aç"],
    NeedsApproval => [
        "Windows didn’t approve the change",
        "Windows 未批准此更改",
        "Windows 未核准此變更",
        "Windows がこの変更を承認しませんでした",
        "Windows не разрешила изменение",
        "Windows değişikliği onaylamadı"
    ],
    Quit => ["Quit", "退出", "結束", "終了", "Завершить", "Çık"],
    AddNewDeviceButton => ["+ Add New Device", "+ 添加新设备", "+ 加入新裝置", "+ 新しいデバイスを追加", "+ Добавить новое устройство", "+ Yeni Cihaz Ekle"],
    AddNewDevice => ["Add New Device", "添加新设备", "加入新裝置", "新しいデバイスを追加", "Добавить новое устройство", "Yeni Cihaz Ekle"],
    EnterCode => [
        "Enter the pairing code on your device.",
        "在客户端输入配对码",
        "在裝置上輸入配對碼",
        "デバイスでペアリングコードを入力してください。",
        "Введите код сопряжения на устройстве.",
        "Eşleme kodunu cihazınızda girin."
    ],
    Typing => ["“{}” is typing…", "「{}」正在输入…", "「{}」正在輸入…", "「{}」が入力中…", "«{}» вводит код…", "“{}” yazıyor…"],
    EnterPassword => [
        "Enter this PC’s sign-in password on your device.",
        "在客户端输入本机登录密码",
        "在裝置上輸入本機登入密碼",
        "デバイスでこの PC のサインインパスワードを入力してください。",
        "Введите пароль входа этого ПК на устройстве.",
        "Bu PC’nin oturum açma parolasını cihazınızda girin."
    ],
    EnterPasswordOn => [
        "Enter this PC’s sign-in password on “{}”.",
        "在「{}」上输入本机登录密码",
        "在「{}」上輸入本機登入密碼",
        "「{}」でこの PC のサインインパスワードを入力してください。",
        "Введите пароль входа этого ПК на «{}».",
        "Bu PC’nin oturum açma parolasını “{}” üzerinde girin."
    ],
    ClosesIn => ["Closes in {}", "{} 后关闭", "{} 後關閉", "あと {} で終了", "Закроется через {}", "{} içinde kapanır"],
    PairedDevices => ["Paired Devices", "已配对的设备", "已配對的裝置", "ペアリング済みのデバイス", "Сопряжённые устройства", "Eşlenmiş Cihazlar"],
    NoDevices => ["No devices", "暂无设备", "尚無裝置", "デバイスはありません", "Нет устройств", "Cihaz yok"],
    Rename => ["Rename", "重命名", "重新命名", "名前を変更", "Переименовать", "Yeniden Adlandır"],
    SaveName => ["Save Name", "保存名称", "儲存名稱", "名前を保存", "Сохранить имя", "Adı Kaydet"],
    Cancel => ["Cancel", "取消", "取消", "キャンセル", "Отменить", "Vazgeç"],
    Copy => ["Copy", "拷贝", "拷貝", "コピー", "Скопировать", "Kopyala"],
    Copied => ["Copied", "已拷贝", "已拷貝", "コピーしました", "Скопировано", "Kopyalandı"],
    Remove => ["Remove", "移除", "移除", "取り除く", "Убрать", "Kaldır"],
    VirtualDisplay => ["Virtual Display", "虚拟显示器", "虛擬顯示器", "仮想ディスプレイ", "Виртуальный дисплей", "Sanal Ekran"],
    DisplayIdle => [
        "Off until a device streams",
        "串流时才开启",
        "串流時才開啟",
        "ストリーミング中のみオン",
        "Включается только при трансляции",
        "Yalnızca yayın sırasında açık"
    ],
    DisplayInUse => ["On for a device", "正在为设备使用", "正在供裝置使用", "デバイスで使用中", "Используется устройством", "Bir cihaz kullanıyor"],
    DisplayMissing => [
        "Not installed: devices show this PC’s monitor",
        "未安装：设备将显示本机屏幕",
        "未安裝：裝置將顯示本機螢幕",
        "未インストール：この PC のモニターを表示します",
        "Не установлен: показывается монитор ПК",
        "Yüklü değil: cihazlar PC’nin ekranını gösterir"
    ],
    DisplayNeedsAdmin => [
        "Needs the host to run as administrator",
        "需要以管理员身份运行",
        "需要以系統管理員身分執行",
        "管理者として実行する必要があります",
        "Нужен запуск от имени администратора",
        "Yönetici olarak çalıştırılması gerekiyor"
    ],
    Password => ["Sign-in Password", "登录密码", "登入密碼", "サインインパスワード", "Пароль входа", "Oturum Açma Parolası"],
    PasswordAsked => ["Asked when pairing", "配对时需要输入", "配對時需要輸入", "ペアリング時に必要", "Запрашивается при сопряжении", "Eşlerken sorulur"],
    TailnetOff => [
        "Off: phones reach this PC only on the same network",
        "未开启：手机只能在同一网络下连接这台电脑",
        "未開啟：手機只能在同一網路下連線這台電腦",
        "オフ：同じネットワークのスマートフォンだけが接続できます",
        "Выкл.: телефоны подключаются только из той же сети",
        "Kapalı: telefonlar yalnızca aynı ağdan bağlanır"
    ],
    TailnetSigningIn => [
        "Waiting for you to sign in in the browser",
        "等待在浏览器中登录",
        "等待在瀏覽器中登入",
        "ブラウザでのサインインを待っています",
        "Ожидание входа в браузере",
        "Tarayıcıda oturum açmanız bekleniyor"
    ],
    TailnetOn => ["Connected: {}", "已连接：{}", "已連線：{}", "接続済み：{}", "Подключено: {}", "Bağlı: {}"],
    TailnetConnecting => ["Connecting…", "正在连接…", "正在連線…", "接続中…", "Подключение…", "Bağlanıyor…"],
    TailnetFailed => [
        "Couldn’t connect: {}",
        "无法连接：{}",
        "無法連線：{}",
        "接続できません：{}",
        "Не удалось подключиться: {}",
        "Bağlanılamadı: {}"
    ],
    TailnetSignIn => ["Sign In", "登录", "登入", "サインイン", "Войти", "Oturum Aç"],
    TailnetSignOut => ["Sign Out", "退出登录", "登出", "サインアウト", "Выйти", "Oturumu Kapat"],
    RemoteOff => [
        "Off: reach this PC from afar through your own Cloudflare account",
        "未开启：通过你自己的 Cloudflare 账号远程连接这台电脑",
        "未開啟：透過你自己的 Cloudflare 帳號遠端連線這台電腦",
        "オフ：自分の Cloudflare アカウント経由で、離れた場所からこの PC に接続できます",
        "Выкл.: удалённый доступ к этому ПК через ваш аккаунт Cloudflare",
        "Kapalı: bu PC'ye kendi Cloudflare hesabınız üzerinden uzaktan bağlanın"
    ],
    RemoteOn => ["On · {}", "已开启 · {}", "已開啟 · {}", "オン · {}", "Вкл. · {}", "Açık · {}"],
    RemoteWaitingForBrowser => [
        "Waiting for approval in the browser…",
        "等待浏览器授权…",
        "等待瀏覽器授權…",
        "ブラウザでの承認を待っています…",
        "Ожидание подтверждения в браузере…",
        "Tarayıcıda onay bekleniyor…"
    ],
    RemoteSettingUp => [
        "Setting up resources…",
        "正在初始化资源…",
        "正在初始化資源…",
        "リソースを準備中…",
        "Подготовка ресурсов…",
        "Kaynaklar hazırlanıyor…"
    ],
    RemoteContinue => ["Continue", "继续登录", "繼續登入", "サインインを続ける", "Продолжить вход", "Girişe Devam Et"],
    RemoteTurnOffMenu => ["Turn Off…", "关闭…", "關閉…", "オフにする…", "Выключить…", "Kapat…"],
    RemoteTurnOff => ["Turn Off", "关闭", "關閉", "オフにする", "Выключить", "Kapat"],
    RemoteTurnOffAndDelete => [
        "Turn Off and Delete Data",
        "关闭，并清空相关数据",
        "關閉，並清除相關資料",
        "オフにしてデータを削除",
        "Выключить и удалить данные",
        "Kapat ve Verileri Sil"
    ],
    RemoteTurningOff => ["Turning off…", "正在关闭…", "正在關閉…", "オフにしています…", "Выключение…", "Kapatılıyor…"],
    RemoteTurnOnFailed => [
        "Couldn’t turn on remote access: {}",
        "无法开启远程连接：{}",
        "無法開啟遠端連線：{}",
        "リモート接続をオンにできませんでした：{}",
        "Не удалось включить удалённый доступ: {}",
        "Uzaktan erişim açılamadı: {}"
    ],
    RemoteCheckFailed => [
        "Couldn’t check for connection requests: {}",
        "检查连接请求失败：{}",
        "檢查連線請求失敗：{}",
        "接続リクエストを確認できませんでした：{}",
        "Не удалось проверить запросы на подключение: {}",
        "Bağlantı istekleri denetlenemedi: {}"
    ],
    RemoteTeardownFailed => [
        "Couldn’t delete the resources in your Cloudflare account ({}). You can delete them in the Cloudflare dashboard.",
        "没能删除 Cloudflare 账号中的资源（{}），可在 Cloudflare 控制台中手动删除",
        "未能刪除 Cloudflare 帳號中的資源（{}），可在 Cloudflare 主控台中手動刪除",
        "Cloudflare アカウントのリソースを削除できませんでした（{}）。Cloudflare ダッシュボードで削除できます。",
        "Не удалось удалить ресурсы в аккаунте Cloudflare ({}). Их можно удалить в панели Cloudflare.",
        "Cloudflare hesabınızdaki kaynaklar silinemedi ({}). Bunları Cloudflare panosunda silebilirsiniz."
    ],
    CloudflarePermissionsIntro => [
        "Pinnace will get these permissions",
        "Pinnace 将获取以下权限",
        "Pinnace 將取得以下權限",
        "Pinnace は次の権限を取得します",
        "Pinnace получит следующие разрешения",
        "Pinnace şu izinleri alacak"
    ],
    CloudflareD1Title => [
        "D1 Database Access",
        "D1 数据库读写",
        "D1 資料庫讀寫",
        "D1 データベースの読み書き",
        "Чтение и запись в базу данных D1",
        "D1 Veritabanı Erişimi"
    ],
    CloudflareD1Detail => [
        "Creates a separate database that your devices use to exchange addresses so they can connect.",
        "创建独立的数据库，用于在设备间交换通信地址以建立连接。",
        "建立獨立的資料庫，用於在裝置間交換通訊位址以建立連線。",
        "デバイス間で接続先のアドレスを交換するための専用データベースを作成します。",
        "Создаёт отдельную базу данных, через которую устройства обмениваются адресами для подключения.",
        "Cihazlarınızın bağlanmak için adres paylaştığı ayrı bir veritabanı oluşturur."
    ],
    CloudflareRealtimeTitle => ["Realtime", "Realtime", "Realtime", "Realtime", "Realtime", "Realtime"],
    CloudflareRealtimeDetail => [
        "Generates a TURN key, used to relay end-to-end encrypted traffic when a peer-to-peer connection fails.",
        "生成 TURN 服务密钥，在 P2P 失败时用于端到端加密中转。",
        "產生 TURN 服務金鑰，在 P2P 失敗時用於端對端加密中繼。",
        "TURN キーを生成し、P2P 接続に失敗したときにエンドツーエンドで暗号化された通信を中継します。",
        "Создаёт ключ TURN для ретрансляции трафика со сквозным шифрованием, если прямое P2P-соединение не удалось.",
        "P2P bağlantı kurulamadığında uçtan uca şifreli trafiği aktarmak için bir TURN anahtarı oluşturur."
    ],
    CloudflareAccountTitle => [
        "Account Info & Billing",
        "账号信息及账单",
        "帳號資訊及帳單",
        "アカウント情報と請求",
        "Данные аккаунта и счета",
        "Hesap Bilgileri ve Faturalama"
    ],
    CloudflareAccountDetail => [
        "Identifies your account and reads its current D1 and TURN usage.",
        "识别所属账号并获取当前 D1 读写与 TURN 用量。",
        "識別所屬帳號並取得目前的 D1 讀寫與 TURN 用量。",
        "アカウントを識別し、現在の D1 と TURN の使用量を取得します。",
        "Определяет ваш аккаунт и получает текущее использование D1 и TURN.",
        "Hesabınızı tanır ve güncel D1 ile TURN kullanımını okur."
    ],
    CloudflareOfflineTitle => [
        "Stay Signed In",
        "保持登录状态",
        "保持登入狀態",
        "サインインしたままにする",
        "Оставаться в системе",
        "Oturumu Açık Tut"
    ],
    CloudflareOfflineDetail => [
        "Renews access automatically, so you don't have to authorize again every hour.",
        "自动续期访问凭证，避免每小时重新授权。",
        "自動續期存取憑證，避免每小時重新授權。",
        "アクセス権を自動で更新するので、1時間ごとに認証し直す必要はありません。",
        "Доступ продлевается автоматически, и не нужно авторизоваться заново каждый час.",
        "Erişimi otomatik olarak yeniler, böylece her saat yeniden yetki vermeniz gerekmez."
    ],
    CloudflareFreeTier => [
        "Cloudflare's free allowance is generous: D1 includes 5 million reads and 100,000 writes a day, and TURN relaying is free for the first 1,000 GB each month, then $0.05/GB. No card is needed.",
        "Cloudflare 提供了充足的免费额度：D1 数据库每天享 500 万次读 / 10 万次写免费额度；TURN 中转服务每月前 1000 GB 流量免费，超额按 $0.05/GB 计费。您无需绑卡即可使用。",
        "Cloudflare 提供了充足的免費額度：D1 資料庫每天享 500 萬次讀取 / 10 萬次寫入免費額度；TURN 中繼服務每月前 1000 GB 流量免費，超額按 $0.05/GB 計費。您無需綁定信用卡即可使用。",
        "Cloudflare には十分な無料枠があります。D1 データベースは1日あたり読み取り500万回・書き込み10万回まで無料、TURN 中継は毎月最初の1,000 GBまで無料で、超過分は $0.05/GB です。カードの登録は不要です。",
        "У Cloudflare щедрый бесплатный лимит: база данных D1 — 5 млн чтений и 100 тыс. записей в день, ретрансляция TURN — первые 1000 ГБ в месяц бесплатно, далее $0,05 за ГБ. Привязывать карту не нужно.",
        "Cloudflare cömert bir ücretsiz kullanım sunar: D1 veritabanında günde 5 milyon okuma ve 100.000 yazma ücretsizdir; TURN aktarımında her ayın ilk 1.000 GB'ı ücretsiz, sonrası GB başına 0,05 $'dır. Kart eklemeniz gerekmez."
    ],
    CloudflareDenied => [
        "Cloudflare refused the request: {}",
        "Cloudflare 拒绝了请求：{}",
        "Cloudflare 拒絕了請求：{}",
        "Cloudflare にリクエストを拒否されました：{}",
        "Cloudflare отклонил запрос: {}",
        "Cloudflare isteği reddetti: {}"
    ],
    CloudflareMalformed => [
        "Cloudflare sent a reply Pinnace can't read. ({})",
        "无法识别 Cloudflare 的回复（{}）",
        "無法識別 Cloudflare 的回覆（{}）",
        "Cloudflare から読み取れない応答が返されました。（{}）",
        "Cloudflare прислал ответ, который Pinnace не может прочитать. ({})",
        "Cloudflare, Pinnace'in okuyamadığı bir yanıt gönderdi. ({})"
    ],
    CloudflareNoRefreshToken => [
        "Cloudflare didn't provide a refresh token. The OAuth client must allow the refresh_token grant and the offline_access scope.",
        "Cloudflare 没有给刷新令牌：OAuth 客户端需要允许 refresh_token 授权方式和 offline_access 权限",
        "Cloudflare 沒有提供更新權杖：OAuth 用戶端需要允許 refresh_token 授權方式和 offline_access 權限",
        "Cloudflare からリフレッシュトークンが返されませんでした。OAuth クライアントで refresh_token グラントと offline_access スコープを許可する必要があります。",
        "Cloudflare не выдал токен обновления. Клиент OAuth должен разрешать тип доступа refresh_token и область offline_access.",
        "Cloudflare yenileme belirteci vermedi. OAuth istemcisi refresh_token yetki türüne ve offline_access kapsamına izin vermelidir."
    ],
    CloudflareSignInExpired => [
        "Your Cloudflare sign-in has expired. Turn on remote access again. ({})",
        "Cloudflare 登录已失效，需要重新开启远程连接（{}）",
        "Cloudflare 登入已失效，需要重新開啟遠端連線（{}）",
        "Cloudflare のサインインの有効期限が切れました。リモート接続をもう一度オンにしてください。（{}）",
        "Срок входа в Cloudflare истёк. Снова включите удалённый доступ. ({})",
        "Cloudflare girişinizin süresi doldu. Uzaktan erişimi yeniden açın. ({})"
    ],
    CloudflareNoAccount => [
        "This Cloudflare sign-in can't see any account.",
        "这个 Cloudflare 登录看不到任何账号",
        "這個 Cloudflare 登入看不到任何帳號",
        "この Cloudflare のサインインではアカウントが見つかりません。",
        "При этом входе в Cloudflare не видно ни одного аккаунта.",
        "Bu Cloudflare girişi hiçbir hesabı göremiyor."
    ],
    CloudflareUnreachable => [
        "Couldn’t reach Cloudflare: {}",
        "无法连接 Cloudflare：{}",
        "無法連線 Cloudflare：{}",
        "Cloudflare に接続できません：{}",
        "Не удалось связаться с Cloudflare: {}",
        "Cloudflare'e ulaşılamadı: {}"
    ],
    SystemService => ["System Service", "系统服务", "系統服務", "システムサービス", "Системная служба", "Sistem Hizmeti"],
    ServiceOff => [
        "Off: the lock screen and administrator prompts can’t be seen or used from the phone",
        "未开启：手机看不到也操作不了锁屏和管理员确认框",
        "未開啟：手機看不到也操作不了鎖定畫面和系統管理員確認框",
        "オフ：ロック画面と管理者の確認画面はスマートフォンから見ることも操作することもできません",
        "Выкл.: экран блокировки и запросы администратора не видны и недоступны с телефона",
        "Kapalı: kilit ekranı ve yönetici onayları telefondan görülemez ve kullanılamaz"
    ],
    ServiceTurnOn => ["Turn On", "开启", "開啟", "オンにする", "Включить", "Aç"],
    ServiceOn => [
        "On: the phone sees and works the lock screen and administrator prompts",
        "已开启：手机可以看到并操作锁屏和管理员确认框",
        "已開啟：手機可以看到並操作鎖定畫面和系統管理員確認框",
        "オン：スマートフォンでロック画面と管理者の確認画面を見て操作できます",
        "Вкл.: телефон видит экран блокировки и запросы администратора и управляет ими",
        "Açık: telefon kilit ekranını ve yönetici onaylarını görür ve kullanır"
    ],
    ServiceHowToTurnOff => [
        "To turn it off, run pinnace-host --uninstall-service as an administrator.",
        "如需关闭，请以管理员身份运行 pinnace-host --uninstall-service。",
        "如需關閉，請以系統管理員身分執行 pinnace-host --uninstall-service。",
        "オフにするには、管理者として pinnace-host --uninstall-service を実行してください。",
        "Чтобы выключить, запустите pinnace-host --uninstall-service от имени администратора.",
        "Kapatmak için pinnace-host --uninstall-service komutunu yönetici olarak çalıştırın."
    ],
    ServiceInstalled => [
        "The system service is installed and starts its own copy of the host",
        "系统服务已安装，它会自行启动 Pinnace Host",
        "系統服務已安裝，它會自行啟動 Pinnace Host",
        "システムサービスはインストール済みで、自身で Pinnace Host を起動します",
        "Системная служба установлена и сама запускает Pinnace Host",
        "Sistem hizmeti yüklü ve Pinnace Host'u kendisi başlatır"
    ],
    Log => ["Log", "日志", "記錄", "ログ", "Журнал", "Günlük"],
    Open => ["Open", "打开", "打開", "開く", "Открыть", "Aç"],
    OpenPanel => ["Open Pinnace Host", "打开 Pinnace Host", "打開 Pinnace Host", "Pinnace Host を開く", "Открыть Pinnace Host", "Pinnace Host’u Aç"],
    ListenFailed => [
        "Can’t listen for connections: {}",
        "无法启动监听服务：{}",
        "無法啟動監聽服務：{}",
        "接続を待ち受けできません：{}",
        "Не удаётся ожидать подключения: {}",
        "Bağlantılar dinlenemiyor: {}"
    ],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_follow_windows() {
        assert_eq!(Language::of(0x0409), Language::English);
        assert_eq!(Language::of(0x0804), Language::SimplifiedChinese);
        assert_eq!(Language::of(0x0404), Language::TraditionalChinese);
        assert_eq!(Language::of(0x0c04), Language::TraditionalChinese);
        assert_eq!(Language::of(0x0411), Language::Japanese);
        assert_eq!(Language::of(0x0419), Language::Russian);
        assert_eq!(Language::of(0x041f), Language::Turkish);
        assert_eq!(Language::of(0x040c), Language::English);
    }
}
