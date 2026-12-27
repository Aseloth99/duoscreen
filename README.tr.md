<h1 align="center">DuoScreen</h1>

<p align="center"><img alt="DuoScreen simgesi" src="assets/icon.svg" width="96"></p>

<p align="center"><strong>İkinci bir Windows bilgisayarını, yerel ağ üzerinden ana bilgisayarın ek ekranı olarak kullanın.</strong></p>

<p align="center"><a href="README.md">English</a> | <b>Türkçe</b></p>

<p align="center">
  <img alt="Lisans: MIT" src="https://img.shields.io/badge/license-MIT-blue">
  <img alt="Platform: Windows 10 ve 11" src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078D4">
  <img alt="Tauri 2" src="https://img.shields.io/badge/Tauri-2-24C8DB">
  <img alt="Arka uç: Rust" src="https://img.shields.io/badge/backend-Rust-DEA584">
  <img alt="Svelte 5" src="https://img.shields.io/badge/Svelte-5-FF3E00">
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/duoscreen-dark.webp">
    <img alt="DuoScreen bir dizüstüyle genişletilmiş ekran paylaşırken, örnek verilerle" src="docs/images/duoscreen-light.webp" width="720">
  </picture>
</p>

DuoScreen bir dizüstünü (ya da ikinci herhangi bir Windows bilgisayarını) ana bilgisayarınızın genişletilmiş ekranına çevirir. Ana bilgisayar (**gönderici**) bir ekranı yakalar, ekran kartının donanım kodlayıcısıyla sıkıştırır ve yerel ağ üzerinden şifreli olarak gönderir; ikinci bilgisayar (**alıcı**) görüntüyü tam ekran gösterir. Tek exe iki işi de yapar: ilk açılışta rol seçilir, iki bilgisayar bir kez iki ekranda da görünen 6 haneli bir kodla eşleştirilir, sonra kendiliğinden bağlanırlar.

Görüntü ne web görünümünden ne de bir sunucudan geçer: doğrudan Direct3D 11 hattıdır (Desktop Duplication, Media Foundation donanım kodlayıcı ve çözücüleri, flip-model takas zinciri). Ayarlar penceresi, Svelte 5 arayüzlü küçük bir Tauri 2 uygulamasıdır.

## Öne çıkanlar

- **Genişlet ya da yansıt.** Sanal ekran sürücüsü kuruluysa (bkz. [Gereksinimler](#gereksinimler)) alıcı, Windows'un diğer ekranların yanına yerleştirebildiği gerçek bir ek ekran olur ("Genişlet"); sürücü yoksa bir ekran yansıtılır. DuoScreen oturum başlarken sanal ekranı açar, alıcının çözünürlüğüne göre boyutlandırır ve oturum bitince yeniden kapatır. Tepsi menüsü ikisi arasında tek tıkla geçer ("Ana Ekranı Yansıt" / "Ekranı Genişlet").
- **Alıcıya özel Ekran Boyutu.** Her alıcı kendi ekranından daha küçük bir genişletilmiş ekran isteyebilir (örneğin 2880×1620 bir dizüstü için 1920×1080): Windows'un ölçeklendirmesine dokunmadan yazılar ve pencereler daha büyük görünür; her alıcı kendi seçimini saklar.
- **Düşük gecikme.** Donanım H.264 ya da iki ekran kartı da yapabiliyorsa HEVC 4:4:4 ("Keskin Yazı"), Reed-Solomon hata düzeltme, kaybolan paketlerin yeniden gönderilmesi, hız sınırlamalı gönderim ve alıcının 250 ms'de bir gönderdiği raporlarla bit hızı ve kare hızı uyarlaması.
- **Eşleştirme ve şifreleme.** Her kurulumun kendi Ed25519 kimliği vardır. Her bağlantıda yeni bir X25519 anahtar değişimi, dört mesajlık imzalı el sıkışma ve tekrar korumalı AES-256-GCM kullanılır; 6 haneli eşleştirme kodu iki tarafın anahtar özetinden çıkar, araya giren biri iki ekranda aynı kodu üretemez.
- **Kodla Bağlan.** İki bilgisayar birbirini göremediğinde (istemci yalıtımlı kampüs Wi-Fi'si, iki ayrı ağ) 9 haneli bir kod diğer tarafı bulur ve bilgisayarlar doğrudan bağlanır (UDP delik açma). Herkese açık bir aktarıcıdan (ntfy.sh) yalnızca mühürlü adres listeleri geçer; görüntü asla geçmez.
- **Diğer bilgisayardan kontrol (isteğe bağlı).** Alıcının faresi, klavyesi, dokunmatik ekranı ve kalemi paylaşılan ekranda çalışabilir.
- **Sesi diğer bilgisayarda çalma**, **pano paylaşımı** (düz yazı) ve **dosya aktarımı** (dosyaları pencereye sürükleyin; `İndirilenler\DuoScreen` klasörüne gelir ve hiçbir zaman açılmaz).
- Sade bir sonuç cümlesi ve önerilen kalite ön ayarıyla **bağlantı testi**, alıcıda **F2 katmanı** (kodek, fps, gecikme, bit hızı, kayıp), **Son Oturumlar**, uyuyan alıcı için **Wake-on-LAN** ve **tanı dosyası** (zip).
- **Pilde tasarruf:** pille çalışırken görüntü 30 fps'de, daha düşük bit hızıyla tutulur; iki taraf da gigabit Ethernet'teyse **kablolu bağlantı** gösterilir.
- **Sunum Modu** (oturum sürerken DuoScreen'in kendi bildirimleri bekler), **kurulum sihirbazı**, **Ctrl+Alt+D** kısayolu, temaya uyan tepsi menüsü, açık / koyu / sistem teması, on renkte Neumorfik ya da Cam tasarım, Türkçe ve İngilizce.
- **Kendini güncelleme:** açılıştan kısa süre sonra ve 4 saatte bir denetleme, SHA-256 doğrulaması ve süren bir oturumu asla kesmeyen kurulum; açılışta sürekli hata veren yeni sürüm geri alınır.

## Gereksinimler

- Aynı ağda (ya da kodla ulaşılabilen) **Windows 10 (1903 ya da sonrası) veya Windows 11** çalışan iki x64 bilgisayar.
- **WebView2** (Windows 10 ve 11'de hazır gelir) ve **Media Foundation**. Windows'un "N" sürümlerinde Medya Özellik Paketi gerekir.
- **Gönderici:** donanım video kodlayıcısı olan bir NVIDIA, AMD ya da Intel ekran kartı (görüntünün olduğu ekran kartınınki kullanılır). Yoksa ya da "Yazılımla Kodla" açıksa Windows'un kendi H.264 kodlayıcısı işlemcide çalışır (en çok 1080p ve 60 fps). **Alıcı:** donanım çözücü varsa o kullanılır, yoksa yazılımla çözülür.
- **"Genişlet" için:** bir sanal ekran sürücüsü, örneğin [VirtualDrivers/Virtual-Display-Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) (MIT lisanslı, ayrı bir proje). DuoScreen hiçbir sürücüyü içermez, kurmaz ya da değiştirmez: "Sürücüyü Kur" düğmesi yalnızca o projenin resmi sürümler sayfasını açar, kurulumu siz yaparsınız. Sürücü yoksa DuoScreen bir ekranı yansıtır (ek ekran için bir HDMI sahte ekran adaptörü de olur).
- Wi-Fi ile çalışır; en az bir tarafta 5 GHz ya da kablo önerilir.

**Android:** Android alıcısı (telefon ya da tableti ek ekran yapma) geliştiriliyor. Henüz bu depoda değil.

## Kurulum

### Resmi sürüm

**https://macik.com.tr** adresinden indirin. DuoScreen tek, taşınabilir bir exe'dir ve ayarlarını `%APPDATA%\DuoScreen` içinde tutar; C çalışma zamanı exe'ye gömülüdür, Visual C++ paketi gerekmez.

Her [GitHub sürümünde](https://github.com/Aseloth99/duoscreen/releases/latest) ayrıca bu deponun o sürüm etiketindeki kaynağından derlenmiş bir exe bulunur. Güncellemelerini resmi sürümle aynı kanaldan alır.

**Katılımsız kurulum:** aynı exe `DuoScreen-Katılımsız.exe` adıyla kaydedilip (adında "Katılımsız" ya da "Katilimsiz" geçmesi yeter) açılınca programı bu kullanıcıya kurar; soru sormaz, yönetici izni istemez: `%LOCALAPPDATA%\Programs\DuoScreen` klasörüne kopyalanır, Başlat menüsü ve masaüstü kısayolu ile Ayarlar > Uygulamalar'da bir kaydı olur, oradan kaldırılabilir (ya da `DuoScreen.exe --kaldir`; sessiz kaldırma için `--sessiz` eklenir). Başka bir adla exe taşınabilir olarak çalışır.

### Kaynaktan

Bkz. [Derleme](#derleme).

## Kullanım

1. DuoScreen'i iki bilgisayarda da açın. Kurulum sihirbazı rolü sorar: **Bu Bilgisayar Ekranını Paylaşır** (gönderici) ya da **Bu Bilgisayar Ek Ekran Olur** (alıcı).
2. Göndericide listeden alıcıyı seçin ve iki ekranda da aynı 6 haneli kodun göründüğünü doğrulayın. Eşleştirme yalnızca bir kez gerekir.
3. **Paylaşımı Başlat**'a (ya da **Ctrl+Alt+D**'ye) basın. Alıcıda **Esc** tam ekran görüntüyü kapatır (diğer bilgisayardan kontrol açıkken **Shift+Esc**), **F2** katmanı gösterir, **Ctrl+Alt+D** görüntüyü yeniden açar.

Windows güvenlik duvarı sorduğunda DuoScreen'e **özel ağlarda** izin verin. Ağ "Ortak" olarak işaretliyse DuoScreen bunu söyler ve ağ ayarlarını sizin için açar; güvenlik duvarı kurallarını ya da ağ türünü kendisi asla değiştirmez.

## Ağ

| Port (varsayılan) | Ne | Dinleyen taraf |
|---|---|---|
| 39500/UDP | keşif (yayın sorgusu ve yanıtı) | alıcı |
| 39501/TCP | denetim kanalı (şifreli) | alıcı |
| 39502/UDP | görüntü, imleç, ölçümler, geri bildirim (şifreli) | alıcı |

Port tabanı Ayarlar > Ağ'da değiştirilebilir (iki bilgisayarda aynı olmalı). Bağlantıyı gönderici başlatır; bu yüzden güvenlik duvarı izni alıcıda önemlidir.

Ağınızın dışına çıkanlar:

- **Güncelleme denetimi:** DuoScreen 4 saatte bir (ve açılıştan kısa süre sonra) uygulamanın adı ve kurulu sürümüyle `https://macik.com.tr/api/updates/check` adresine sorar. Denetleme yalnızca sorar, hiçbir şey indirmez. Ayarlar > Güncelleme'den kapatılabilir.
- **Kodla Bağlan** (yalnızca kullandığınızda): koddan türetilen (PBKDF2) bir konu adı altında ntfy.sh'e mühürlü adres listeleri ve genel adresi öğrenmek için Cloudflare ve Google'a STUN istekleri.

## Derleme

Gerekenler: Rust (stable, MSVC araç zinciri), Node.js 20 ya da sonrası.

```powershell
npm ci
npm run build                                                   # arayüz build\ klasörüne
cargo build --release -p duoscreen --features custom-protocol   # arayüzü içinde DuoScreen.exe
cargo build --release -p duo-cli                                # duoscreen-cli.exe (tanılama)
```

Çıktılar `target\release\duoscreen.exe` ve `target\release\duoscreen-cli.exe`. `custom-protocol` özelliği derlenmiş arayüzü exe'ye gömer; o olmadan exe vite geliştirme sunucusunu bekler (`npm run dev`, 127.0.0.1:39508). Tek başına `npm run dev` arayüzü tarayıcıda sahte bir arka uçla gösterir.

`duoscreen-cli` bir tanılama aracıdır: `list` (ekranlar ve ekran kartları), `caps` (kodlayıcılar ve çözücüler), `loopback` (gönderici ve alıcı tek süreçte, 127.0.0.1 üzerinden, yapay kayıpla), `display plan` ("Genişlet"in ne yapacağı, salt okunur).

## Testler

```powershell
npm test                            # node --test: arayüz kuralları, metinler, arka uç sözleşmesi, sahte arka uç
npm run check                       # svelte-check
cargo test --release --workspace    # Rust birim ve uçtan uca testleri (döngü oturumları, dosya aktarımı, kodla bağlanma)
```

Üç Rust testi `#[ignore]` ile işaretlidir: uzun bir kodek değiştirme denemesi ve gerçek internete çıkan bir test (bilerek `cargo test --release -- --ignored` ile çalıştırılır), bir de kendi testinin başlattığı pano alt süreci. Güncelleme testleri gerçek ağa çıkmaz: 127.0.0.1'de küçük bir HTTP sunucusu açarlar.

## Proje yapısı

| Klasör | İçerik |
|---|---|
| `crates/duo-core` | platformdan bağımsız mantık: protokol ve paket biçimi, FEC, kare bölme ve NACK, hız sınırlama, hız denetimi, bağlantı kalitesi, el sıkışma ve şifreleme, eşleştirme, ayarlar, kodek pazarlığı |
| `crates/duo-media` | Windows medya katmanı: Desktop Duplication ile yakalama, imleç şekilleri, Media Foundation kodlayıcı ve çözücüleri, D3D11 video işleme, tam ekran sunucu, ses, girdi, sanal ekranın anlaşılması |
| `crates/duo-engine` | motor: soketler, keşif, şifreli denetim kanalı, eşleştirme, gönderici ve alıcı oturumları, kodla bağlanma, dosya aktarımı, arayüzün arkasındaki uygulama servisi |
| `crates/duo-cli` | `duoscreen-cli.exe` tanılama aracı |
| `src-tauri` | Tauri 2 uygulaması: pencere, tepsi, komutlar, açılışta başlatma, kendini güncelleme, katılımsız kurulum |
| `src` | ayarlar arayüzü (SvelteKit + TypeScript); Rust ile sözleşme `src/lib/api.ts` |
| `tests` | arayüz testleri (node) |

## Lisans

[MIT](LICENSE) © 2026 Mustafa Açık. Resmi site: https://macik.com.tr.
