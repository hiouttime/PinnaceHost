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
