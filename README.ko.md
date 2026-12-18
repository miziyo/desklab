[English](README.md) · **한국어** · [日本語](README.ja.md)

# desk lab

desk lab은 내 PC에서 AI 코딩 에이전트를 돌리는 연구용 책상입니다. PC나 휴대폰의 브라우저에서
에이전트와 대화합니다. 에이전트는 그 PC의 프로젝트 폴더에서 일합니다.

터미널과 설정 파일을 다루고 싶지 않은 연구자를 위해 만들었습니다. 시작 설정 화면에서 버튼으로
에이전트, 휴대폰 접속, 프로젝트 폴더를 연결합니다.

프로그램과 데이터 폴더의 이름은 `labdesk`입니다.

> **Preview.** 초기 판입니다. Windows 판은 매일 쓰고 있습니다. macOS와 Linux 판은 릴리스마다 단위
> 시험을 통과하지만, 실제로 써 본 일은 아직 적습니다.

## 하는 일

- **에이전트**: Claude Code, Codex, pi. 모두 내 PC에서 내 로그인으로 돕니다
  ([에이전트와 약관](#에이전트와-약관) 참고).
- **세션**: 여러 대화를 동시에, 대화마다 프로젝트 폴더 하나. 파일을 올리고, 에이전트가 만든
  파일을 보고, 지난 세션으로 돌아갑니다.
- **휴대폰 접속**: [Tailscale](https://tailscale.com)로 같은 세션을 휴대폰에서 엽니다. 인터넷에
  포트를 열지 않습니다.
- **턴 검토**: 두 번째 모델이 에이전트의 답을 확인하고 찾은 것을 보여 줄 수 있습니다.
- **목표 순환**: 목표를 주면 에이전트가 끝나거나 예산을 다 쓸 때까지 단계별로 일합니다.
- **PowerPoint**: 앱 안에서 슬라이드를 보고, 누르거나 끌어서 에이전트가 고칠 곳을 고릅니다.
- **보고서**: 세션을 HTML이나 Markdown으로 내보냅니다.
- **업데이트**: 새 릴리스가 나오면 알려 주고, 버튼 하나로 스스로 업데이트합니다.
- **추가 기능 (설정해야 켜짐)**: 연구 위키, PC 밖 폴더로 백업 (OneDrive, Dropbox, USB 디스크,
  NAS), 설명 영상.

화면은 영어와 한국어입니다. 브라우저 언어를 따르고, 설정에서 바꿀 수 있습니다. 에이전트는
내가 보낸 메시지의 언어로 답합니다.

## 설치

### Windows

1. [최신 릴리스](../../releases/latest)에서 `labdesk-windows-x86_64.zip`을 받습니다.
2. 내 폴더에 압축을 풉니다. 예: `C:\desklab`.
3. `labdesk.exe`를 두 번 누릅니다. 브라우저에 시작 설정 화면이 열립니다.
4. 시작 설정 화면에서 다음을 합니다.
   1. 에이전트를 연결합니다. PC에 없으면 **설치**를 누르고, 열린 창에서 로그인합니다.
   2. 휴대폰 접속을 켭니다 (선택). Tailscale을 설치하고 로그인한 뒤 **휴대폰 접속 켜기**를
      누르고, 휴대폰으로 QR 코드를 찍습니다.
   3. 프로젝트 폴더를 추가합니다.
   4. desk lab을 늘 켜 두려면 **PC에 로그인하면 labdesk 자동 시작**을 켭니다. 휴대폰에서 쓰려면
      켜 두어야 합니다.

시작 설정 화면은 ⚙ 설정의 **시작 설정 다시 보기**로 다시 엽니다.

### macOS와 Linux (preview)

1. [최신 릴리스](../../releases/latest)에서 내 시스템용 zip을 받습니다
   (Apple silicon은 `labdesk-macos-aarch64.zip`, Linux는 `labdesk-linux-x86_64.zip`).
2. 압축을 풀고, 그 폴더의 터미널에서 `./labdesk`를 실행합니다.
3. Windows처럼 시작 설정 화면을 따릅니다.

프로그램에는 서명이 없습니다. macOS가 실행을 막으면 그 폴더에서
`xattr -d com.apple.quarantine labdesk*`를 한 번 실행합니다.

### 소스에서 빌드

[Rust](https://www.rust-lang.org/tools/install)(stable, edition 2024)가 필요합니다.

```sh
cargo build --release
./target/release/labdesk        # Windows: target\release\labdesk.exe
```

명령줄 옵션은 `labdesk --help`로 봅니다.

## 데이터 위치

- 앱 데이터 (세션, 설정, 로그): Windows는 `%USERPROFILE%\.labdesk`, macOS와 Linux는
  `~/.local/share/labdesk`.
- 새 프로젝트: 다른 폴더를 추가하지 않으면 `문서\labdesk` (또는 `~/labdesk-projects`).

desk lab은 `127.0.0.1`에서만 기다립니다. 들어오는 길은 두 가지입니다.

- PC에서: 이 PC에서만 통하는 열쇠 (시작 설정 화면이 이 열쇠로 열립니다).
- 다른 기기에서: `tailscale serve`를 거친 내 Tailscale 로그인.

desk lab은 개발자에게 아무것도 보내지 않습니다. 몇 시간마다 GitHub에 새 릴리스가 있는지만
묻습니다. 에이전트는 내 로그인으로 각자의 서비스와 통신합니다.

## 에이전트와 약관

desk lab은 내가 설치한 에이전트 프로그램을 띄웁니다. 로그인 정보를 읽거나, 저장하거나, 넘기지
않습니다. 에이전트마다 공식 로그인 방법을 씁니다. 예: Claude Code는 `claude auth login`, Codex는
`codex login`. desk lab은 Claude Code를 고치지 않고 그대로 실행합니다.

**각 서비스의 약관을 지키는 것은 사용자의 책임입니다.**

pi 설치 버튼은 ChatGPT 로그인이나 API 키를 안내합니다. Claude 구독 로그인은 안내하지 않습니다.

## 라이선스

[MIT](LICENSE). desk lab을 쓰고, 고치고, 나눌 수 있습니다. 내 프로젝트에 넣어도 됩니다.

desk lab에는 다른 프로젝트의 코드와 글꼴이 각자의 라이선스로 들어 있습니다.
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)를 봅니다.
