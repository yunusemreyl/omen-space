<div align="center">
  <img src="images/omenspace.png" alt="OMEN Space Logosu" width="110" />

  # OMEN Space

  **HP OMEN, Victus ve Transcend dizüstü bilgisayarlar için yerel Linux donanım kontrol merkezi.**  
  Sıfıra yakın sistem yükü için baştan sona **Rust** ile **GTK4 ve Libadwaita** kullanılarak geliştirilmiştir.

  <p>
    <a href="https://github.com/yunusemreyl/omen-space/releases/latest">
      <img src="https://img.shields.io/badge/S%C3%BCr%C3%BCm-v2.6.3-e11d48?style=flat-square" alt="Sürüm v2.6.3" />
    </a>
    <a href="LICENSE">
      <img src="https://img.shields.io/badge/Lisans-GPL--3.0-10b981?style=flat-square" alt="Lisans" />
    </a>
    <img src="https://img.shields.io/badge/Dil-Rust-f97316?style=flat-square" alt="Rust" />
    <img src="https://img.shields.io/badge/Aray%C3%BCz-GTK4%20%2B%20Libadwaita-3b82f6?style=flat-square" alt="GTK4" />
  </p>

  <p>
    <a href="README.md">English</a> · <b>Türkçe</b> · <a href="README.es.md">Español</a> · <a href="README.zh-CN.md">简体中文</a>
  </p>

  <br />
  <img src="images/perf.png" width="92%" alt="OMEN Space — Performans ve Sabit Telemetri Çubuğu" />
</div>

---

## Genel Bakış

**OMEN Space**, ağır arka plan araçlarının yerini ~3 MB boyutunda yerel bir Rust daemon'ı ve akıcı bir GTK4 masaüstü arayüzü ile alır. Yetkili bir D-Bus servisi üzerinden doğrudan HP WMI/ACPI arayüzleri, Embedded Controller (EC) yazmaçları, Intel RAPL / MSR, AMD Ryzen SMU ve USB HID aydınlatma denetleyicileriyle iletişim kurar.

| Modül | Özellikler |
| :--- | :--- |
| **Performans ve Soğutma** | `Eco`, `Balanced` ve `Performance` BIOS termal profilleri; akıllı `Auto` soğutma, `Max` fan modu, tek tıkla **Yeni Önayar** kaydıyla bağımsız CPU & GPU çok noktalı özel fan eğrileri, **EC'ye Devret**, fan toz temizleme modu ve sabit **alt telemetri çubuğu** (`CPU`, `GPU`, `RAM`, `NVMe`, `Pil`). |
| **Sistem İzleme** | CPU ve GPU için canlı **Güç / Sıcaklık / Yük** 60 saniyelik alan grafikleri, anlık güç ve aktif mod özet şeridi, disk başına depolama kullanımı (`NVMe`/`SSD`/`HDD`), ayrıntılı **Pil ve Güç** sağlığı telemetrisi ve firmware bilgileri (`OS`, `BIOS`, `EC`, `NVIDIA`). |
| **Güç ve Pil** | Histerezisli HP WMI `0x2B` / yerel pil şarj sınırlayıcı (`stop`/`start` eşikleri, kapalıyken `hold` koruması, tek seferlik %100 baypas), gerçek zamanlı Intel RAPL `PL1`/`PL2` güç limitleri, `TCC Offset`, MSR voltaj düşürme (`UV_LOCK` algılama), GPU Dynamic Boost (`cTGP`/`PPAB`) ve AMD Ryzen SMU ayarları. |
| **Grafik Seçici (MUX & PRIME)** | BIOS `/sys/devices/platform/hp-wmi/gpu_mux_supported_modes` destekli donanım doğrulamalı **Hybrid**, **Discrete (dGPU)**, **Advanced Optimus** ve **Integrated** geçişi, canlı ekran yönlendirmesi, pasif `D3cold` durumu ve tek tıkla Steam/uygulama **PRIME Offload** başlatma komutu kopyalama. |
| **RGB Stüdyosu** | 4 Bölgeli OMEN, Tek Bölgeli Victus, kasa Lightbar'ı, Desktop RGB ve tuş bazlı HID RGB (Darfon `0d62:54bf` / `0d62:30bf` + Primax `0xFF13` McuSDK2); daemon senkronlu önizleme, kayıtlı tuş önayarları, fiziksel lamba kalibrasyonu, EN/DE/TR-Q klavye düzeni seçimi ve düşük gecikmeli animasyonlar. |
| **Hızlı Kontrol HUD (`Shift+F2`, özelleştirilebilir)** | Klavye kısayolları (`1–3`, `Q/W/E`), çoklu cihaz evdev kısayol desteği ve sistem tepsisi ile ana arayüzle anlık senkronize canlı telemetri çubuğuna sahip yerel Libadwaita yüzen katmanı. |
| **Birleşik Ayar Merkezi** | Tek tıkla GitHub **Tam Sistem Dökümü**, OTA + `fwupd` (LVFS) güncelleme denetimi, çakışma algılama, Feral GameMode tetikleyicisi, tek dosyada ayar yedekleme/geri yükleme ve uygulama bazlı profiller içeren **Genel \| Güncellemeler \| Tanılama** sekmeleri. |

---

## Kurulum

Dağıtımınızı otomatik olarak algılamak, derleme bağımlılıklarını kurmak, çalışma alanını derlemek ve DKMS çekirdek sürücülerini (`hp-wmi` & `hp-omen-extra`) kaydetmek için tek satırlık kurulum komutunu çalıştırın:

```bash
curl -sSL https://raw.githubusercontent.com/yunusemreyl/omen-space/main/install.sh | sudo bash -s -- --stable
```

`main` dalındaki en güncel commit'leri doğrudan takip etmek için:

```bash
curl -sSL https://raw.githubusercontent.com/yunusemreyl/omen-space/main/install.sh | sudo bash -s -- --canary
```

<details>
<summary><b>Manuel Kurulum, Arch Linux (PKGBUILD), NixOS ve Kaldırma</b></summary>

#### Manuel Kurulum (Ubuntu/Debian, Fedora, Arch, openSUSE)
```bash
git clone https://github.com/yunusemreyl/omen-space.git
cd omen-space
sudo ./setup.sh install
```

#### Arch Linux (`makepkg`)
```bash
git clone https://github.com/yunusemreyl/omen-space.git
cd omen-space
makepkg -si
```

#### NixOS (Flakes)
```bash
nix profile install github:yunusemreyl/omen-space
```

#### Güncelleme veya Kaldırma
```bash
sudo ./setup.sh update      # Son değişiklikleri çek, yeniden derle ve kur
sudo ./setup.sh uninstall   # Daemon, arayüz ve DKMS modüllerini temiz şekilde kaldır
```
</details>

---

## Arayüz Galerisi

<p align="center">
  <img src="images/monitor.png" width="49%" alt="Sistem İzleme" />
  <img src="images/undervolt.png" width="49%" alt="Güç ve Pil" />
</p>
<p align="center">
  <img src="images/mux.png" width="49%" alt="Grafik Seçici (MUX)" />
  <img src="images/keyboard.png" width="49%" alt="RGB Stüdyosu" />
</p>
<p align="center">
  <img src="images/appprofiles.png" width="49%" alt="Profil Yöneticisi" />
  <img src="images/settings.png" width="49%" alt="Ayarlar Merkezi" />
</p>

<details>
<summary><b>Diğer Görünümler (Hızlı Kontrol HUD, Güncellemeler, Tanılama ve Etkileşimli CLI)</b></summary>
<br />
<p align="center">
  <img src="images/updater.png" width="49%" alt="Ayarlar — Güncellemeler" />
  <img src="images/diagnostic.png" width="49%" alt="Ayarlar — Tanılama" />
</p>
<p align="center">
  <img src="images/overlay.png" width="46%" alt="OMEN Hızlı Kontrol HUD" />
  <img src="images/cli.png" width="49%" alt="Etkileşimli CLI" />
</p>
</details>

---

## Mimari

| Bileşen | Rolü |
| :--- | :--- |
| **`omen-space-daemon`** | D-Bus (`org.hp.omen.*`) üzerinden WMI, ACPI, sysfs, EC, MSR/RAPL ve HID cihazlarını yöneten root servisi (`systemd` ve yerel `OpenRC`). |
| **`omen-gui`** | Gecikmesiz sayfa başlatmalı, ölçeklenebilir arayüzlü (`Ctrl+Shift+Artı` / `Eksi`) ve anlık yerelleştirmeli (**English**, **Türkçe**, **Español**, **简体中文**) yerel GTK4 + Libadwaita masaüstü uygulaması. |
| **`omen-overlay`** | Daemon ve ana arayüz ile gerçek zamanlı senkronize çalışan hafif Hızlı Kontrol HUD'u (varsayılan `Shift+F2`, Ayarlar'dan değiştirilebilir). |
| **`omen-tray`** | Hızlı profil geçişi ve arka plan kısayol dinleme için StatusNotifierItem sistem tepsisi uygulaması. |
| **`omen-cli`** | Betiklenebilir komut satırı arayüzü ve etkileşimli TUI (`omen-cli system info`, `omen-cli overlay toggle`, `omen-cli system check-update`). |
| **`hp-omen-extra`** | Fan PWM, termal profiller, GPU TGP/PPAB ve RGB bölgelerini sunan, Secure Boot MOK otomatik imzalamalı (`.ko.xz`/`.ko.zst`) özel DKMS çekirdek sürücü paketi (`hp-wmi` + `hp-omen-extra`). |

---

## v2.6.3 Yenilikleri

- **Sol Kenar Çubuğu Güncelleme Bildirimi (`#427`):** `omen-gui`, GitHub güncellemelerini arka planda asenkron kontrol eder ve yeni sürüm ya da commit yayınlandığında sol kenar çubuğunda sade bir bildirim gösterir; tıklandığında doğrudan **Ayarlar → Güncellemeler** sekmesine geçer.
- **Ayarları Yedekleme ve Geri Yükleme (`#420`, `#421`):** Tüm daemon ayarlarını, arayüz tercihlerini ve fan/klavye önayarlarını **Ayarlar → Yedekleme ve Geri Yükleme**, `omen-cli system export-settings|import-settings` veya `org.hp.omen.Settings` üzerinden tek bir JSON dosyasına aktarın ve geri yükleyin.
- **Feral GameMode Tetikleyicisi ve Uygulama Profili Düzeltmeleri (`#410`, `#413`, `#414`):** `gamemoded` altında oyun çalışırken güç profili ve fan modunu otomatik değiştirir (`--gamemode-watch`, `omen-cli power gamemode`) ve uygulama profillerindeki `"Eco"` / fan modu eşlemesini düzeltir.
- **Sürücü Güvenlik Koruması, Onar Düğmesi, `uleds` Senkronizasyonu ve Pil `hold` Yedeği (`#405`–`#408`):** Önce-derle sürücü yükseltmeleri ve **Ayarlar → Güncellemeler → Onar**, masaüstü klavye arka aydınlatma senkronizasyonu (`uleds`), `omen-cli fetch` içinde canlı `cTGP`/`Boost` gösterimi ve `hold` (`0x2B`) desteklenmediğinde `auto` kapanış yedeği.
- **`8EDD` 0W PL1/PL2 ve `platform-profile` Düzeltmesi, `8D88` Başlangıç Optimizasyonu, `88F7` / `8C2F` Kartları, AMD dGPU ve RGB İyileştirmeleri (`#404`, `#409`, `#412`, `#415`, `#416`, `#428`):** `8EDD`/`8EEC`/`8EEF` modellerinde 0W CPU limit kilitlenmesini önler, `platform-profile/` dizin düğümlerini atlar, `8D88` başlangıç süresini optimize eder (~18 sn → hızlı), `88F7` ve `8C2F` desteğini doğrular, ayrık AMD GPU'ları D3cold'dan uyandırmadan algılar ve `Reactive` / Primax `hw_effects` / `Starlight` / `Raindrop` / `Ripple` efektlerini düzeltir.

---

## Belgelendirme ve Güvenlik

- **[Değişiklik Günlüğü (Changelog)](CHANGELOG.md)** · **[Güvenlik Politikası](SECURITY.md)**
- **[Mimari Haritası](docs/architecture.md)** · **[Arka Uç Daemon](docs/backend.md)** · **[Çekirdek Sürücüsü](docs/driver.md)** · **[Arayüz](docs/gui.md)** · **[CLI](docs/cli.md)** · **[Katkıda Bulunma](docs/CONTRIBUTING.md)**

---

## Katkıda Bulunanlar ve Lisans

**GPL-3.0 Lisansı** ile lisanslanmıştır.

- **[yunusemreyl](https://github.com/yunusemreyl)** — Baş Geliştirici
- **[tuxov](https://github.com/tuxov)** — Çekirdek Modülü Lideri
- Topluluk katkıcıları: [@aloshy0](https://github.com/aloshy0), [@henfiber](https://github.com/henfiber), [@adrianatencia](https://github.com/adrianatencia), [@CodesRahul96](https://github.com/CodesRahul96), [@xcellsior](https://github.com/xcellsior), [@TitoTFP](https://github.com/TitoTFP), [@SafSaf0999](https://github.com/SafSaf0999), [@yijean34-source](https://github.com/yijean34-source), [@ManOfDiamond](https://github.com/ManOfDiamond), [@ASPRNG-PRGMR](https://github.com/ASPRNG-PRGMR), [@WoofahRayetCode](https://github.com/WoofahRayetCode), [@ktarxhun](https://github.com/ktarxhun), [@Dmitriy-Romanov](https://github.com/Dmitriy-Romanov), [@Megh-Rana](https://github.com/Megh-Rana), [@GarsGeekGM](https://github.com/GarsGeekGM), [@ShyVortex](https://github.com/ShyVortex), [@CrosserGamer](https://github.com/CrosserGamer), [@rayyanekaputra](https://github.com/rayyanekaputra), [@darmovys](https://github.com/darmovys), [@elsinoro](https://github.com/elsinoro), [@NotPittan](https://github.com/NotPittan), [@EttoreCSenatore](https://github.com/EttoreCSenatore) ve [@Lusty1455](https://github.com/Lusty1455).

*Sorumluluk Reddi: OMEN Space bağımsız bir açık kaynak projesidir; HP Inc. ile bağlantılı değildir ve HP Inc. tarafından desteklenmemektedir.*
