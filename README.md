<p align="center">
  <img src="assets/app.png" width="96" alt="YouTube Playlist Downloader Icon" />
</p>

# YouTube Playlist Downloader (Windows GUI)

[English](README_EN.md) | **한국어**

Windows 10/11에서 YouTube 및 YouTube Music 플레이리스트를 **MP3** 또는 **MP4**로 저장하는 **단일 실행 파일(`.exe`)** Rust GUI 프로그램입니다.

> 이전 Python CLI 버전의 코드는 Git 커밋 이력에 그대로 보존되어 있습니다.

## 주요 기능

- **단일 실행 파일(`.exe`)**: 순수 Rust GUI(`eframe` / `egui`)로 빌드되어 WebView2나 Node.js 같은 별도 런타임 없이 단독 실행됩니다.
- **플레이리스트 사전 검토 및 썸네일 미리보기**: URL을 불러오면 포함된 영상의 **썸네일, 제목, 채널명, 재생 시간**을 카드 목록으로 확인하고 제목/채널 검색으로 빠르게 필터링할 수 있습니다.
- **MP3 / MP4 포맷 및 품질 선택**:
  - **MP3 (오디오)**: ffmpeg VBR 품질 `0`(최고 음질) ~ `9`(최소 용량) 선택
  - **MP4 (비디오)**: `최고 화질 (Best)`, `1080p 이하`, `720p 이하`, `480p 이하` 선택 (`--merge-output-format mp4`)
- **원하는 영상만 선택/제외**: 각 항목의 체크박스로 개별 제외가 가능하며 `전체 선택`, `전체 해제`, `선택 반전` 및 `blacklist.txt` 불러오기를 지원합니다.
- **출력 폴더 지정 및 자동 정리**:
  - 기본 저장 위치: Windows 시스템 `다운로드` 폴더 아래 `<플레이리스트_이름>` 하위 폴더 자동 생성 (Windows 금지 문자·예약어 자동 안전화)
  - `폴더 선택...`으로 원하는 경로를 지정하거나 하위 폴더 생성 옵션을 끌 수 있습니다.
- **`yt-dlp` / `ffmpeg` 자동 탐지 및 원클릭 설치**: 누락된 도구가 있으면 앱 상단 버튼으로 직접 내려받아 설치·업데이트할 수 있습니다.
- **고급 옵션**: 썸네일 임베드, 메타데이터 추가, Android 클라이언트 fallback(`403` 우회), Netscape 형식 쿠키 파일(`--cookies`) 지원.

## 사용 방법

1. `ytm-downloader-gui.exe`를 실행합니다.
2. 상단 상태 배지에서 `yt-dlp` 또는 `ffmpeg`가 **미설치**로 표시되면 우측 상단의 **`누락 도구 자동 설치`** 버튼을 클릭합니다.
3. **플레이리스트 URL** 입력란에 YouTube 또는 YouTube Music 플레이리스트 주소를 넣고 **`불러오기`**(또는 `Enter`)를 누릅니다.
4. 목록에서 썸네일과 곡 정보를 확인한 뒤, 제외할 항목의 체크를 해제합니다.
5. **저장 형식 / 품질**(`MP3` 또는 `MP4`)과 **출력 폴더**를 확인하고 하단의 **`선택 항목 다운로드`** 버튼을 클릭합니다.

## 외부 도구(`yt-dlp`, `ffmpeg`) 탐색 순서

프로그램은 다음 순서로 외부 도구를 자동 탐지합니다.

1. `ytm-downloader-gui.exe`와 같은 폴더 (`yt-dlp.exe`, `ffmpeg.exe`)
2. 앱 로컬 도구 폴더 (`%LOCALAPPDATA%\ytm-downloader-gui\bin`)
3. 시스템 `PATH` (`yt-dlp`의 경우 `python -m yt_dlp` fallback 포함)

> 자동 설치 기능을 사용하면 `%LOCALAPPDATA%\ytm-downloader-gui\bin` 경로에 `yt-dlp.exe`와 `ffmpeg.exe`가 설치됩니다.

## 소스에서 빌드하기

### 요구 사항

- Windows 10 또는 Windows 11
- Rust 툴체인 (`x86_64-pc-windows-gnu` 또는 `x86_64-pc-windows-msvc`)
- `x86_64-pc-windows-gnu` 환경에서는 Windows 아이콘 리소스(`.rc`) 컴파일을 위해 `windres` (MinGW-W64 binutils)가 필요합니다.

### 테스트 및 릴리스 빌드

```powershell
# 단위 테스트 실행
cargo test

# 정적 검사
cargo check --all-targets

# 릴리스 단일 .exe 빌드
cargo build --release
```

빌드가 완료되면 `target\release\ytm-downloader-gui.exe` 단일 실행 파일이 생성됩니다.

## 문제 해결

- **도구 자동 설치 실패**: 방화벽 또는 네트워크 상태를 확인하거나, `yt-dlp.exe`와 `ffmpeg.exe`를 수동으로 받아 `.exe`와 같은 폴더에 배치한 뒤 **`재탐색`**을 누르세요.
- **로그인 또는 연령 확인 오류**: 브라우저에서 내보낸 Netscape 형식 쿠키 파일을 `▶ 고급 옵션` → `쿠키 선택...`으로 지정하세요.
- **일부 영상 다운로드 실패**: 하단 **`로그 보기`**에서 상세 원인을 확인할 수 있으며, 필요 시 `▶ 고급 옵션`에서 **Android 클라이언트 fallback**을 켜고 다시 시도하세요.

## 라이선스

[MIT License](LICENSE)
