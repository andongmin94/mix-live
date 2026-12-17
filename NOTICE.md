# 출처 및 라이선스 상태

MixLive의 라우팅·보컬 체인·검사 앱 코드는 신규 구현이다. SoundCraft/FilmCraft/Splitwave,
Steinberg SDK, Microsoft driver sample 소스를 직접 복사하거나 vendoring하지 않았다.
VST3 API는 아래 Rust 호스팅 라이브러리와 그 의존성을 통해 사용한다.

제품 전체 라이선스는 미정이다. 임의로 MIT/Apache 라이선스를 부여하지 않았으며
Cargo 패키지는 `publish = false`다. 외부 의존성의 라이선스는 별도로 유지한다.
사용자 음성, 유료 플러그인 바이너리·프리셋, SDK 및 외부 드라이버 바이너리는 포함하지 않는다.
ASIO feature는 꺼져 있다. 공식 설치 파일·드라이버 릴리스는 하지 않는다.

## 직접 의존성

정확한 전이 의존성은 Cargo.lock을 따른다. 전체 제품 라이선스 선택을 대신하지 않는다.

- GPUI Deck (Apache-2.0), `andongmin94/gpui-deck`:
  https://github.com/andongmin94/gpui-deck/tree/78c0898ccb6feba03e3a3243ac7d4729fd80aee6
  이 revision의 Button/Switch/Slider/SliderThumb/Select/Input/ScrollArea/Root를 의존성으로 재사용한다. 앱의 색상과 레이아웃은
  MixLive가 정의하며 slider 표시의 배치는 upstream `two_styles` 예제의 계약을 따른다.
  원본은 GPUI Kit v0.9.0에서 분리되었고 Copyright 2024–2026 Longbridge를 포함한다.
  원본 라이선스 전문은 `licenses/gpui-deck-APACHE-2.0.txt`에 보존한다. 별도 NOTICE는 없다.
- GPUI pre / platform 0.3.12 (Apache-2.0), Zed Industries:
  https://crates.io/crates/gpui-pre/0.3.12
  https://crates.io/crates/gpui-pre-platform/0.3.12
  GPUI Deck과 같은 engine family를 정확히 고정하며 Windows 네이티브 backend를 사용한다.
  원본 Copyright 2022–2025 Zed Industries와 라이선스 전문은
  `licenses/gpui-APACHE-2.0.txt`에 보존한다. 바이너리 artifact에도 두 고지를 포함한다.

- CPAL 0.18.2 (Apache-2.0): https://github.com/RustAudio/cpal/tree/v0.18.2
  `realtime` feature를 켜 장치 callback 스레드의 우선순위를 올린다.
- audio_thread_priority 0.35.1 (MPL-2.0), Mozilla: https://github.com/padenot/audio_thread_priority
  CPAL `realtime`의 의존성이며 처리 worker와 앱 캡처 스레드에서도 직접 사용한다. 원본을 수정하지 않았다.
  MPL-2.0은 파일 단위 copyleft이므로 배포 시 이 라이브러리의 소스 위치와 라이선스를 함께 고지한다.
  소스: https://crates.io/crates/audio_thread_priority/0.35.1
  전문은 `licenses/audio-thread-priority-MPL-2.0.txt`, registry checksum: `7b1b4a0adbf971420cca66a75361a1190f34a6762d66361e5cde03dda35d1ed3`.
- wasapi 0.27.0 (MIT): https://github.com/HEnquist/wasapi-rs/tree/v0.27.0
  기존 CPAL endpoint 경로와 분리한 Windows process-loopback에만 사용한다.
  원본 라이선스는 licenses/wasapi-MIT.txt에 보존한다. Registry checksum: `58b35dbcb6fae6fbaba9f6f52a22686bb405978ee112ed6eb33d98bd63c97583`.
- sysinfo 0.31.4 (MIT): https://github.com/GuillaumeGomez/sysinfo/tree/v0.31.4
  기존 lock에 있는 패키지의 process 조회 API를 직접 사용한다. 원본 고지는 licenses/sysinfo-MIT.txt.
  실행 파일 경로, PID, parent, 시작 시각만 요청한다.
- Rubato 5.0.1 (MIT OR Apache-2.0): https://github.com/HEnquist/rubato
- rtrb 0.4.0 (MIT OR Apache-2.0): https://github.com/mgeier/rtrb
- clap 4.6 (MIT OR Apache-2.0): https://github.com/clap-rs/clap
- biquad 0.6.0 (MIT OR Apache-2.0), Emil Fresk: https://github.com/korken89/biquad-rs
  Registry checksum: `8dee8f423f64504139bdc53d7fbe6a1cd8eff4f354be3652e7cf26385c9f1cb4`.
  신규 필터 구현을 복사하지 않고 라이브러리로 링크한다. coefficient와 DF2T API를 확인했다.
  biquad가 사용하는 num-traits 0.2.19의 libm feature 때문에 libm 0.2.16이 추가된다.
- vst3-host 0.11.1 (MIT), Helge Sverre:
  https://github.com/HelgeSverre/rust-vst3-host/tree/6c64cdffc6740cce0b4c5b6916724697b0ef9ff8
  기본 features를 끄고 Windows의 검사·편집·파일 처리 및 선택적 라이브 worker에서 사용한다.
  VST3 bindings (`vst3`), libloading 등의 전이 의존성을 포함하며 원본 저작권을 유지한다.
- serde / serde_json (MIT OR Apache-2.0), tempfile (MIT OR Apache-2.0),
  wait-timeout (MIT OR Apache-2.0): 설정 직렬화·새 파일 원자 저장·검사 자식 프로세스 제한.

필터 근거: Robert Bristow-Johnson의 Audio EQ Cookbook을 구현한 biquad를 사용한다.
https://www.w3.org/TR/audio-eq-cookbook/
컴프레서와 디에서는 MixLive의 소규모 streaming 구현이며 기존 제품의 모델링이나
청취 품질 동등성을 주장하지 않는다. 기술 조사 자료는 DESIGN.md를 함께 참조한다.

## 검사용 외부 소스

CI가 고정 commit에서 가져오는 다음 fixture는 저장소에 복사하거나 제품에 배포하지 않는다.
- `coupler-rs/vst3-rs` (`MIT OR Apache-2.0`), commit `b2a45f2d40e602eff5a224b41613735388868590`의 gain example.
- `HelgeSverre/rust-vst3-host` (`MIT`), commit `6c64cdffc6740cce0b4c5b6916724697b0ef9ff8`의 test-plugin.

## vst3-host MIT 고지

Copyright (c) 2026 Helge Sverre

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## biquad MIT 선택 고지

원문 LICENSE-MIT blob: `815d6c02a70f1aa7b99ab323ba14f048a0a2ec83`.

Copyright (c) 2018

Permission is hereby granted, free of charge, to any
person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the
Software without restriction, including without
limitation the rights to use, copy, modify, merge,
publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software
is furnished to do so, subject to the following
conditions:

The above copyright notice and this permission notice
shall be included in all copies or substantial portions
of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF
ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED
TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT
SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR
IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.

## WAV 처리 의존성

- hound 3.5.1, Ruud van Asseldonk (Apache-2.0): https://github.com/ruuda/hound
  WAV 파서·writer를 라이브러리로 재사용한다. 자체 WAV 파서를 만들지 않았다.
  crates.io registry checksum: `62adaabb884c94955b19907d60019f4e145d091c75345379e70d1ee696f7854f`.
  runtime 전이 의존성이 없으며 기존 lockfile의 다른 패키지 버전은 변경하지 않았다.

## 원본 편집창

- 기존 vst3-host 0.11.1의 PluginWindow를 재사용한다. egui/WebView 의존성은 켜지 않는다.
- winapi 0.3.9 (MIT OR Apache-2.0): https://docs.rs/crate/winapi/0.3.9
  기존 전이 의존성을 직접 선언하며 버전·checksum은 바꾸지 않았다. Win32 MSG와
  PeekMessageW/TranslateMessage/DispatchMessageW를 통한 메인 스레드 메시지 처리에만 쓴다.

## 장치 Scene 파일

- 기존 serde/serde_json과 tempfile 의존성을 장치 CLI에서도 직접 사용한다.
  JSON 직렬화와 완성된 새 파일 게시를 재사용하며 새 패키지·버전·checksum은 추가하지 않는다.
  DSP crate에는 직렬화 의존성을 넣지 않는다.

## 라이브 VST3 경로

`mixlive-audio-windows`도 기존 잠금 파일의 `vst3-host 0.11.1`을 직접 사용하고,
`mixlive-vst3`의 상태 파일 검증을 재사용한다. 새 외부 패키지 버전이나 원본 코드 복사는 없다.
플러그인은 in-process이며, 메인 스레드의 로딩/상태/종료와 별도 처리 스레드의 processing을
분리한다. 장치 callback 바깥에서도 호스트의 내부 mutex와 plugin 자체 동작의 제약은 남는다.
이 변경은 상용 플러그인 라이선스·인증을 제공하거나 바이너리를 재배포하지 않는다.

## 가상 오디오 드라이버 (개발 소스)

- Cableloom (MIT), Copyright (c) 2026 Cableloom contributors:
  https://github.com/n3dypop/cableloom/tree/130f811310082fd6966b17e76f0ac212e129dbf9
  `drivers/virtual-audio/`의 PortCls/WaveRT adapter·miniport·stream·WDK build 코드는
  해당 revision에서 필요한 부분만 도입하고 고정 PCM32 포맷, MixLive의 세 PnP 장치,
  독립 전송/클럭, RUN 경계의 이력 초기화에 맞게 수정했다. 별도 관리자, VST worker,
  제어 IOCTL, 동적 cable 번호·delay 기능은 가져오지 않았다. 원본 MIT 전문은
  `drivers/virtual-audio/LICENSE`에 보존하며 unsigned 개발 artifact에도 포함한다.
  원본의 실제 driver load와 Windows 장치 연결은 미검증으로 명시되어 있다.
  이 도입은 MixLive 전체에 MIT 라이선스를 부여하거나 Windows 인증을 주장하지 않는다.
- Microsoft WDK/SDK build 26100 및 Visual C++ 2022 toolset을 사용한다.
  현재 CI는 해당 키트가 설치된 windows-2022 이미지를 이용한다.
  InfVerif/Inf2Cat/SignTool은 설치된 WDK/SDK 도구를 호출하며 바이너리를 배포하지 않는다.
  개발용 장치 등록은 DevGen(재배포 불가, 제품 설치용 사용 불가)과 OS의 PnPUtil을 이용한다.
  https://learn.microsoft.com/en-us/windows-hardware/drivers/devtest/devgen-command-syntax
  드라이버 서명/인증은 별도 요구사항이며 Microsoft 서명·인증서 구매·설치는 수행하지 않는다.

## 마이크 음정 관측

- RustFFT 6.4.1 (MIT OR Apache-2.0): https://github.com/ejmahler/RustFFT
  Registry checksum: `21db5f9893e91f41798c88680037dba611ca6674703c1a18601b01a72c8adb89`.
  기존 transitive dependency를 직접 사용한다. 문제가 확인된 pitch-detection 0.3.0은 제거했다.
  FFT 계획·scratch를 재사용하고 중첩 에너지 정규화는 MixLive가 계산한다.
  참고: P. McLeod, G. Wyvill, "A Smarter Way to Find Pitch" (ICMC 2005).
  추가 패키지 없이 primal-check 0.3.4, transpose 0.2.3, strength_reduce 0.2.4 및 기존 num-*를 유지한다.
  원본 MIT 고지 blob: `75dbd461c0fd6d98ea271f2f4be397ff2d8eeaeb`.

Copyright (c) 2015 The RustFFT Developers

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
