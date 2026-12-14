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

        /// The key named `name`, as the panel's .slint files name them.
        pub fn by_name(name: &str) -> Option<T> {
            match name { $(stringify!($key) => Some(T::$key),)* _ => None }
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
    Running => ["Running", "运行正常", "運作正常", "正常に動作中", "Работает", "Çalışıyor"],
    LocalNetwork => ["Local Network", "局域网", "區域網路", "ローカルネットワーク", "Локальная сеть", "Yerel Ağ"],
    NoLocalNetwork => [
        "Not connected to a local network",
        "未连接到局域网",
        "未連線到區域網路",
        "ローカルネットワークに接続されていません",
        "Нет подключения к локальной сети",
        "Yerel ağa bağlı değil"
    ],
    General => ["General", "通用", "一般", "一般", "Основные", "Genel"],
    NeedsApproval => [
        "Windows didn’t approve the change",
        "Windows 未批准此更改",
        "Windows 未核准此變更",
        "Windows がこの変更を承認しませんでした",
        "Windows не разрешила изменение",
        "Windows değişikliği onaylamadı"
    ],
    // Keeping up to date, in the Mac host's words (`Updates.xcstrings`).
    OpenAtStartup => ["Open at Startup", "开机时打开", "開機時打開", "PC の起動時に開く", "Открывать при запуске ПК", "Başlangıçta Aç"],
    AutomaticUpdates => ["Automatic Updates", "自动保持最新", "自動保持最新", "自動アップデート", "Автообновление", "Otomatik Güncellemeler"],
    CheckForUpdates => ["Check for Updates", "检查更新", "檢查更新", "アップデートを確認", "Проверить обновления", "Güncellemeleri Denetle"],
    UpdateTo => ["Update to {}", "更新 {}", "更新至 {}", "{} にアップデート", "Обновить до {}", "Güncelle ({})"],
    UpdatingTo => ["Updating to {}…", "正在更新至 {}…", "正在更新至 {}…", "{} にアップデート中…", "Обновление до {}…", "{} sürümüne güncelleniyor…"],
    UpToDate => ["Up to date", "已是最新", "已是最新版本", "最新です", "Обновлений нет", "Güncel"],
    UpdateUnreachable => [
        "Can’t reach GitHub Releases",
        "无法连接 GitHub Releases",
        "無法連線 GitHub Releases",
        "GitHub Releases に接続できません",
        "Не удаётся подключиться к GitHub Releases",
        "GitHub Releases’a bağlanılamıyor"
    ],
    UpdateDownloadFailed => [
        "Couldn’t download the update",
        "下载更新包失败",
        "下載更新套件失敗",
        "アップデートをダウンロードできませんでした",
        "Не удалось загрузить обновление",
        "Güncelleme indirilemedi"
    ],
    UpdateUntrusted => [
        "The update isn’t signed by Pinnace",
        "更新未通过签名校验",
        "更新未通過簽名驗證",
        "アップデートの署名を確認できません",
        "Подпись обновления не прошла проверку",
        "Güncellemenin imzası doğrulanamadı"
    ],
    UpdateFailed => ["Couldn’t update: {}", "更新失败：{}", "更新失敗：{}", "アップデートできませんでした：{}", "Не удалось обновить: {}", "Güncellenemedi: {}"],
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
    NoDevices => ["No devices", "暂无设备", "尚無裝置", "デバイスはありません", "Нет устройств", "Cihaz yok"],
    Cancel => ["Cancel", "取消", "取消", "キャンセル", "Отменить", "Vazgeç"],
    VirtualDisplay => ["Virtual Display", "虚拟显示器", "虛擬顯示器", "仮想ディスプレイ", "Виртуальный дисплей", "Sanal Ekran"],
    DisplayNeedsAdmin => [
        "Needs the host to run as administrator",
        "需要以管理员身份运行",
        "需要以系統管理員身分執行",
        "管理者として実行する必要があります",
        "Нужен запуск от имени администратора",
        "Yönetici olarak çalıştırılması gerekiyor"
    ],
    RemoteWaitingForBrowser => [
        "Waiting for approval in the browser…",
        "等待浏览器授权…",
        "等待瀏覽器授權…",
        "ブラウザでの承認を待っています…",
        "Ожидание подтверждения в браузере…",
        "Tarayıcıda onay bekleniyor…"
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
        "Not installed: the lock screen and administrator prompts can’t be seen or used from the phone",
        "未安装：手机看不到也操作不了锁屏和管理员确认框",
        "未安裝：手機看不到也操作不了鎖定畫面和系統管理員確認框",
        "未インストール：ロック画面と管理者の確認画面はスマートフォンから見ることも操作することもできません",
        "Не установлена: экран блокировки и запросы администратора не видны и недоступны с телефона",
        "Yüklü değil: kilit ekranı ve yönetici onayları telefondan görülemez ve kullanılamaz"
    ],
    ServiceHowToTurnOff => [
        "To remove Pinnace Host, uninstall it in Settings › Apps.",
        "如需移除，请在“设置 › 应用”中卸载 Pinnace Host。",
        "如需移除，請在「設定 › 應用程式」中解除安裝 Pinnace Host。",
        "削除するには、「設定 › アプリ」で Pinnace Host をアンインストールしてください。",
        "Чтобы удалить Pinnace Host, удалите его в «Параметры › Приложения».",
        "Pinnace Host’u kaldırmak için Ayarlar › Uygulamalar’dan kaldırın."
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
    OpenPanel => ["Open Pinnace Host", "打开 Pinnace Host", "打開 Pinnace Host", "Pinnace Host を開く", "Открыть Pinnace Host", "Pinnace Host’u Aç"],
    ListenFailed => [
        "Can’t listen for connections: {}",
        "无法启动监听服务：{}",
        "無法啟動監聽服務：{}",
        "接続を待ち受けできません：{}",
        "Не удаётся ожидать подключения: {}",
        "Bağlantılar dinlenemiyor: {}"
    ],

    // The welcome guide (`ui/guide.slint`), in the Mac host's words where it says the same.
    SetupGuide => ["Welcome Guide…", "欢迎向导…", "歡迎導覽…", "ようこそガイド…", "Мастер настройки…", "Karşılama Rehberi…"],
    GuideWelcome => ["Welcome", "欢迎", "歡迎", "ようこそ", "Добро пожаловать", "Hoş Geldiniz"],
    WelcomeTitle => ["Welcome to Pinnace", "欢迎使用 Pinnace", "歡迎使用 Pinnace", "Pinnace へようこそ", "Добро пожаловать в Pinnace", "Pinnace’e Hoş Geldiniz"],
    WelcomeSubtitle => [
        "Remote desktop, reimagined for touch.",
        "专为掌上触控重塑的远程桌面",
        "專為掌上觸控重塑的遠端桌面",
        "手のひらのタッチ操作のために再設計されたリモートデスクトップ",
        "Удалённый рабочий стол, переосмысленный для касаний",
        "Dokunmatik kullanım için yeniden tasarlanan uzak masaüstü"
    ],
    FeatureMobileTitle => ["Designed for Touch", "为触摸体验设计", "為觸控體驗設計", "タッチ操作のために設計", "Создан для касаний", "Dokunmatik Deneyim İçin Tasarlandı"],
    FeatureMobileDetail => [
        "Pinnace is carefully crafted for an elegant, efficient remote desktop.",
        "Pinnace 经过精心打磨，为你带来优雅高效的远程桌面体验。",
        "Pinnace 經過精心打磨，為你帶來優雅高效的遠端桌面體驗。",
        "細部まで磨き上げられた Pinnace が、エレガントで効率的なリモートデスクトップ体験をお届けします。",
        "Pinnace тщательно продуман, чтобы удалённый рабочий стол был удобным и быстрым.",
        "Pinnace, zarif ve verimli bir uzak masaüstü deneyimi için özenle geliştirildi."
    ],
    FeatureConnectionTitle => ["Reliable Connections", "稳健的连接体验", "穩健的連線體驗", "安定した接続", "Надёжное подключение", "Güvenilir Bağlantı"],
    FeatureConnectionDetail => [
        "A custom protocol and efficient networking let you connect easily from wherever you are.",
        "定制的协议与高效的组网方案，让你无论身处何地都能轻松连接。",
        "客製化的協定與高效的網路連線方案，讓你無論身在何處都能輕鬆連線。",
        "独自のプロトコルと効率的なネットワーク構成で、どこからでも簡単に接続できます。",
        "Собственный протокол и эффективная сеть позволяют легко подключаться, где бы вы ни были.",
        "Özel protokol ve verimli ağ yapısı sayesinde nerede olursanız olun kolayca bağlanın."
    ],
    FeaturePrivacyTitle => ["Privacy Throughout", "全面的隐私保护", "全面的隱私保護", "徹底したプライバシー保護", "Полная конфиденциальность", "Kapsamlı Gizlilik"],
    FeaturePrivacyDetail => [
        "Pinnace’s server is fully open source; remote data is encrypted all the way and never shared with anyone.",
        "Pinnace 服务端完全开源，远程数据全程加密，也绝不与他人分享。",
        "Pinnace 伺服器端完全開源，遠端資料全程加密，也絕不與他人分享。",
        "Pinnace のサーバ側は完全にオープンソースで、リモートのデータは常に暗号化され、他者と共有されることはありません。",
        "Серверная часть Pinnace полностью открыта, удалённые данные всегда зашифрованы и никому не передаются.",
        "Pinnace’in sunucu tarafı tamamen açık kaynaktır; uzak veriler baştan sona şifrelenir ve kimseyle paylaşılmaz."
    ],
    InstallTitle => ["Ready to Install", "准备安装", "準備安裝", "インストールの準備", "Подготовка к установке", "Yüklemeye Hazır"],
    InstallDetail => [
        "So that Pinnace works properly, the following will be installed on this PC.",
        "为了让 Pinnace 正常工作，将在这台电脑上安装以下内容。",
        "為了讓 Pinnace 正常運作，將在這台電腦上安裝以下內容。",
        "Pinnace が正しく動作するように、この PC に次のものをインストールします。",
        "Для правильной работы Pinnace на этот компьютер будет установлено следующее.",
        "Pinnace’in düzgün çalışması için bu PC’ye aşağıdakiler yüklenecek."
    ],
    DisplayDriverDetail => [
        "Installs a virtual display driver to create virtual displays.",
        "将安装虚拟显示器驱动，以创建虚拟显示器。",
        "將安裝虛擬顯示器驅動程式，以建立虛擬顯示器。",
        "仮想ディスプレイを作成するため、仮想ディスプレイドライバをインストールします。",
        "Устанавливает драйвер виртуального дисплея, чтобы создавать виртуальные дисплеи.",
        "Sanal ekranlar oluşturmak için sanal ekran sürücüsü yüklenir."
    ],
    Install => ["Install", "安装", "安裝", "インストール", "Установить", "Yükle"],
    Installed => ["Installed", "已安装", "已安裝", "インストール済み", "Установлено", "Yüklendi"],
    InstallFolder => ["Install location", "安装位置", "安裝位置", "インストール先", "Папка установки", "Kurulum konumu"],
    ChangeFolder => ["Change…", "更改…", "變更…", "変更…", "Изменить…", "Değiştir…"],
    DisplayInstallFailed => [
        "Not installed: Windows asks an administrator to approve it. The log says why.",
        "未能安装：需要在 Windows 弹出的提示中以管理员身份允许，原因见日志。",
        "未能安裝：需要在 Windows 跳出的提示中以系統管理員身分允許，原因請見記錄。",
        "インストールできませんでした：Windows の確認で管理者として許可する必要があります。理由はログにあります。",
        "Не установлен: Windows просит разрешения администратора. Причина — в журнале.",
        "Yüklenemedi: Windows bir yöneticinin onayını ister. Nedeni günlükte."
    ],
    ServiceDetail => [
        "To handle the lock screen and UAC prompts, and to start properly when the PC turns on, Pinnace needs to be installed as a system service.",
        "为了处理锁屏、UAC 确认框，并确保开机启动正常工作，Pinnace 需要安装为系统服务。",
        "為了處理鎖定畫面、UAC 確認框，並確保開機啟動正常運作，Pinnace 需要安裝為系統服務。",
        "ロック画面と UAC の確認画面を扱い、起動時に正しく開始するため、Pinnace をシステムサービスとしてインストールする必要があります。",
        "Чтобы работать с экраном блокировки и запросами UAC и правильно запускаться при включении, Pinnace нужно установить как системную службу.",
        "Kilit ekranını ve UAC istemlerini yönetmek ve açılışta düzgün başlamak için Pinnace’in sistem hizmeti olarak yüklenmesi gerekir."
    ],
    NetworkTitle => ["Set Up Connections", "配置连接方式", "設定連線方式", "接続方法を設定", "Настройка подключений", "Bağlantıları Ayarla"],
    NetworkDetail => [
        "Tell Pinnace how your devices can find this PC.",
        "告诉 Pinnace 如何帮助客户端找到这台电脑。",
        "設定你的裝置要如何找到這台電腦。",
        "デバイスがこの PC を見つける方法を設定します。",
        "Укажите, как устройства смогут найти этот ПК.",
        "Cihazlarınızın bu PC’yi nasıl bulacağını Pinnace’e söyleyin."
    ],
    LocalNetworkFooter => [
        "Devices on the same network connect to this PC by its local network name or these IP addresses.",
        "客户端在同一网络中时，会通过本地网络名称或这些 IP 地址连接这台电脑。",
        "同一網路中的裝置會透過本地網路名稱或這些 IP 位址連線這台電腦。",
        "同じネットワーク上のデバイスは、ローカルネットワーク名またはこれらの IP アドレスでこの PC に接続します。",
        "Устройства в той же сети подключаются к этому ПК по его локальному сетевому имени или по этим IP-адресам.",
        "Aynı ağdaki cihazlar bu PC’ye yerel ağ adı veya bu IP adresleriyle bağlanır."
    ],
    TailscaleIntro => [
        "A lightweight built-in Tailscale node: no client to install and no system VPN taken. Supports direct connections, custom DERP, and self-hosted servers.",
        "内置轻量 Tailscale 节点，无需安装客户端或占用系统 VPN；支持打洞直连、自定义 DERP 与自建服务器。",
        "內建輕量 Tailscale 節點，無需安裝用戶端或佔用系統 VPN；支援 NAT 穿透直連、自訂 DERP 與自建伺服器。",
        "軽量な Tailscale ノードを内蔵。クライアントのインストールやシステム VPN の占有は不要で、NAT 越えの直接接続、カスタム DERP、セルフホストサーバに対応します。",
        "Встроенный лёгкий узел Tailscale: не нужно устанавливать клиент и занимать системный VPN. Поддерживает прямые подключения, свой DERP и собственные серверы.",
        "Yerleşik hafif Tailscale düğümü: istemci yüklemeniz veya sistem VPN’ini kullanmanız gerekmez. Doğrudan bağlantıları, özel DERP’yi ve kendi sunucunuzu destekler."
    ],
    CloudflareIntro => [
        "Use Cloudflare’s services to connect your devices to this PC over the internet more easily.",
        "借助 Cloudflare 提供的服务，让这台电脑更便捷地在互联网上与客户端建立远程连接。",
        "透過 Cloudflare 提供的服務，讓你的裝置更輕鬆地經由網路遠端連線這台電腦。",
        "Cloudflare のサービスを利用して、インターネット経由でデバイスからこの PC に簡単に接続できるようにします。",
        "Сервисы Cloudflare помогают устройствам проще подключаться к этому ПК через интернет.",
        "Cloudflare hizmetleriyle cihazlarınız bu PC’ye internet üzerinden daha kolay bağlanır."
    ],
    ClientsTitle => ["Add a Device", "添加客户端", "加入裝置", "デバイスを追加", "Добавьте устройство", "Cihaz Ekleyin"],
    ClientsDetail => [
        "Install Pinnace on your phone to connect to this PC anytime.",
        "在手机上安装 Pinnace 客户端，即可随时连接这台电脑。",
        "在手機上安裝 Pinnace，即可隨時連線這台電腦。",
        "スマートフォンに Pinnace をインストールすると、いつでもこの PC に接続できます。",
        "Установите Pinnace на телефон, чтобы подключаться к этому ПК в любое время.",
        "Bu PC’ye istediğiniz zaman bağlanmak için telefonunuza Pinnace’i yükleyin."
    ],
    DownloadTitle => ["Get the App", "下载客户端", "取得 App", "アプリを入手", "Загрузите приложение", "Uygulamayı Edinin"],
    DownloadDetail => [
        "Scan the QR code with your phone, or visit pinnace.app in a browser.",
        "用手机扫描二维码，或在浏览器中访问 pinnace.app。",
        "用手機掃描 QR 碼，或在瀏覽器中前往 pinnace.app。",
        "スマートフォンで QR コードをスキャンするか、ブラウザで pinnace.app にアクセスしてください。",
        "Отсканируйте QR-код телефоном или откройте pinnace.app в браузере.",
        "QR kodunu telefonunuzla tarayın veya tarayıcıda pinnace.app adresini ziyaret edin."
    ],
    ClientsSection => ["Devices", "客户端", "裝置", "デバイス", "Устройства", "Cihazlar"],
    Allowed => ["Allowed", "已允许", "已允許", "許可済み", "Разрешено", "İzin Verildi"],
    ManualGuide => [
        "Other devices: in Pinnace on the device, tap “Add Device”, then click “Add New Device” above and enter the digits and this PC’s Windows password when asked. If the device doesn’t find this PC, choose “Enter Details Manually”, enter {} as the address, and leave the port empty.",
        "其他客户端：在客户端上轻点「添加设备」，再点击上方的「添加新设备」，按提示输入数字和这台电脑的 Windows 登录密码。若客户端没有找到这台电脑，请选择「手动输入详细信息」，地址填写 {}，端口留空。",
        "其他裝置：在裝置的 Pinnace 中點一下「加入裝置」，再按一下上方的「加入新裝置」，依照提示輸入數字和這台電腦的 Windows 登入密碼。若裝置沒有找到這台電腦，請選擇「手動輸入詳細資訊」，位址填寫 {}，通訊埠留空。",
        "その他のデバイス：デバイスの Pinnace で「デバイスを追加」をタップし、上の「新しいデバイスを追加」をクリックして、表示に従って数字とこの PC の Windows パスワードを入力します。デバイスがこの PC を見つけられない場合は、「詳細を手動で入力」を選び、アドレスに {} を入力し、ポートは空欄のままにします。",
        "Другие устройства: в Pinnace на устройстве коснитесь «Добавить устройство», затем нажмите «Добавить новое устройство» выше и введите цифры и пароль Windows этого ПК, когда появится запрос. Если устройство не находит этот ПК, выберите «Ввести данные вручную», укажите адрес {}, а порт оставьте пустым.",
        "Diğer cihazlar: Cihazdaki Pinnace’te “Cihaz Ekle”ye dokunun, ardından yukarıdaki “Yeni Cihaz Ekle”yi tıklayın ve istendiğinde rakamları ve bu PC’nin Windows parolasını girin. Cihaz bu PC’yi bulamazsa “Bilgileri Elle Gir”i seçin, adres olarak {} girin ve portu boş bırakın."
    ],
    // The panel, in the Mac host's `HostPanel` words.
    NotConnected => ["Not connected", "未连接", "未連線", "未接続", "Не подключено", "Bağlı değil"],
    Connected => ["Connected", "已连接", "已連線", "接続済み", "Подключено", "Bağlı"],
    PanelOn => ["On", "已开启", "已開啟", "オン", "Вкл.", "Açık"],
    PanelOff => ["Off", "未开启", "未開啟", "オフ", "Выкл.", "Kapalı"],
    PanelSettingUp => ["Setting up…", "正在配置…", "正在設定…", "設定中…", "Настройка…", "Ayarlanıyor…"],
    SigningIn => ["Signing in…", "正在登录…", "正在登入…", "サインイン中…", "Вход…", "Giriş yapılıyor…"],
    Reconnecting => ["Reconnecting…", "正在重连…", "正在重新連線…", "再接続中…", "Повторное подключение…", "Yeniden bağlanılıyor…"],
    SettingUpResources => [
        "Setting up resources…",
        "正在初始化资源…",
        "正在初始化資源…",
        "リソースを準備中…",
        "Подготовка ресурсов…",
        "Kaynaklar hazırlanıyor…"
    ],
    SignIn => ["Sign In", "登录", "登入", "サインイン", "Войти", "Giriş Yap"],
    SignOut => ["Sign Out", "退出登录", "登出", "サインアウト", "Выйти", "Çıkış Yap"],
    Enable => ["Enable", "启用", "啟用", "有効にする", "Включить", "Etkinleştir"],
    PermissionsAndExtensions => [
        "Permissions & Extensions",
        "权限与扩展",
        "權限與延伸功能",
        "権限と機能拡張",
        "Разрешения и расширения",
        "İzinler ve Uzantılar"
    ],
    PairedManually => [
        "Paired Manually",
        "手动配对的设备",
        "手動配對的裝置",
        "手動でペアリングしたデバイス",
        "Сопряжённые вручную",
        "Elle Eşlenen Cihazlar"
    ],
    TailscaleHint => [
        "Devices on the same Tailscale network are found automatically.",
        "同一个 Tailscale 网络下的设备可自动发现。",
        "同一個 Tailscale 網路下的裝置可自動發現。",
        "同じ Tailscale ネットワークのデバイスは自動的に見つかります。",
        "Устройства в одной сети Tailscale находятся автоматически.",
        "Aynı Tailscale ağındaki cihazlar otomatik olarak bulunur."
    ],
    CloudflareHint => [
        "Devices on the same Cloudflare account are found automatically.",
        "相同 Cloudflare 账号下的设备可被自动发现。",
        "相同 Cloudflare 帳號下的裝置可被自動發現。",
        "同じ Cloudflare アカウントのデバイスは自動的に見つかります。",
        "Устройства с той же учётной записью Cloudflare находятся автоматически.",
        "Aynı Cloudflare hesabındaki cihazlar otomatik olarak bulunur."
    ],
    NatTitle => ["Network Status", "网络状态", "網路狀態", "ネットワークの状態", "Состояние сети", "Ağ Durumu"],
    NatProbing => ["Probing…", "正在检测…", "正在偵測…", "検出中…", "Проверка…", "Algılanıyor…"],
    NatProbeFailed => ["Check Failed", "检查失败", "檢查失敗", "確認できませんでした", "Не удалось проверить", "Denetlenemedi"],
    NatProbeFailedDetail => [
        "Check your network connection.",
        "请检查网络环境。",
        "請檢查網路環境。",
        "ネットワーク環境を確認してください。",
        "Проверьте сетевое подключение.",
        "Ağ bağlantınızı denetleyin."
    ],
    NatOpen => ["Excellent", "非常好", "非常好", "非常に良好", "Отлично", "Mükemmel"],
    NatOpenDetail => [
        "This device has a public address of its own, so other devices can most likely connect to it directly.",
        "这台设备拥有自己的公网地址，其他设备大概率能直接建立连接。",
        "這部裝置擁有自己的公開位址，其他裝置很可能可以直接建立連線。",
        "このデバイスには専用のグローバルアドレスがあるため、ほかのデバイスからはおそらく直接接続できます。",
        "У этого устройства есть собственный публичный адрес, поэтому другие устройства, скорее всего, смогут подключиться к нему напрямую.",
        "Bu aygıtın kendine ait genel bir adresi var; diğer aygıtlar büyük olasılıkla ona doğrudan bağlanabilir."
    ],
    NatCone => [
        "Usually Connects Directly",
        "通常可以直接连接",
        "通常可以直接連線",
        "通常は直接接続できます",
        "Обычно подключается напрямую",
        "Genellikle doğrudan bağlanır"
    ],
    NatConeDetail => [
        "This device’s network is permissive: devices on most networks can connect directly, and only a few networks need a relay.",
        "这台设备的网络环境宽松，大部分网络下的设备都能直接连接，少数网络需要中转。",
        "這部裝置的網路環境寬鬆，大部分網路上的裝置都能直接連線，少數網路需要中繼。",
        "このデバイスのネットワーク環境は制限が緩いため、ほとんどのネットワークのデバイスから直接接続でき、中継が必要なのは一部のネットワークだけです。",
        "Сеть этого устройства нестрогая: устройства из большинства сетей могут подключиться напрямую, и лишь в немногих сетях нужен ретранслятор.",
        "Bu aygıtın ağı esnek: çoğu ağdaki aygıtlar doğrudan bağlanabilir, yalnızca birkaç ağ aktarma hizmeti gerektirir."
    ],
    NatSymmetric => [
        "May Need a Relay",
        "可能需要中转服务",
        "可能需要中繼服務",
        "中継サービスが必要な場合があります",
        "Может понадобиться ретранслятор",
        "Aktarma hizmeti gerekebilir"
    ],
    NatSymmetricDetail => [
        "This device’s network is strict, so a direct peer-to-peer connection most likely won’t work and a relay is needed.",
        "这台设备的网络环境严格，大概率无法直接建立点对点连接，需要借助中转服务。",
        "這部裝置的網路環境嚴格，很可能無法直接建立點對點連線，需要借助中繼服務。",
        "このデバイスのネットワーク環境は制限が厳しいため、直接のピアツーピア接続はおそらくできず、中継サービスが必要です。",
        "Сеть этого устройства строгая, поэтому прямое P2P-подключение, скорее всего, не установится — понадобится ретранслятор.",
        "Bu aygıtın ağı katı; doğrudan eşler arası bağlantı büyük olasılıkla kurulamaz, bir aktarma hizmeti gerekir."
    ],
    NatBlocked => [
        "No Internet Access",
        "无法访问互联网",
        "無法存取網際網路",
        "インターネットに接続できません",
        "Нет доступа к интернету",
        "İnternet erişimi yok"
    ],
    NatBlockedDetail => [
        "This device can’t reach the internet, or the network blocks UDP.",
        "这台设备无法连接互联网，或网络中屏蔽了 UDP。",
        "這部裝置無法連上網際網路，或網路中封鎖了 UDP。",
        "このデバイスはインターネットに接続できないか、ネットワークでUDPがブロックされています。",
        "Это устройство не может подключиться к интернету, или сеть блокирует UDP.",
        "Bu aygıt internete bağlanamıyor ya da ağ UDP’yi engelliyor."
    ],
    NatImprove => ["How to Improve", "如何改善", "如何改善", "改善するには", "Как улучшить", "Nasıl İyileştirilir"],
    NatProbeAgain => ["Probe Again", "重新检测", "重新偵測", "再検出", "Проверить снова", "Yeniden Algıla"],
    SetupBack => ["Back", "上一步", "上一步", "戻る", "Назад", "Geri"],
    SetupContinue => ["Continue", "继续", "繼續", "続ける", "Продолжить", "Devam"],
    SetupDone => ["Done", "完成", "完成", "完了", "Готово", "Bitti"],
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
