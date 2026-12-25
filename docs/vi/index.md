# Phát triển native CIRNETLAB

[English](../en/index.md) · [Tham chiếu lệnh CNL và Cargo](commands.md)

`cnl` build và vận hành hệ thống phát triển Windows x64. Remote quản lý bộ đầu vào chính xác, manifest và trình tự dừng các dịch vụ native. CLI dùng Interface hiện có và tuân theo [kiến trúc mục tiêu CIRNETLAB](https://github.com/cirnetlab/cirnet-rules/blob/master/docs/tai-lieu-kien-tuc-he-thong/cirnetlab-architecture-vi.md).

## CLI native và công cụ được quản lý

Nếu GitHub xác nhận không có runner `macos-26` ARM64 nhận job do thiếu công suất, một workflow riêng có thể chạy lại đúng job đó. Giới hạn là ba lần chạy, tính cả lần chạy lại thủ công. Hệ thống không thử lại nếu đã có bước bắt đầu, kiểm thử lỗi, job khác lỗi hoặc thiếu bằng chứng về nguyên nhân hủy. Khi hết lượt, workflow báo `BLOCKED` và CI native vẫn thất bại.

Trên macOS, tính năng gợi ý cục bộ chỉ chấp nhận hai liên kết hệ thống `/var` và `/tmp` khi chúng trỏ đúng thư mục tương ứng trong `/private`. Tính năng này vẫn từ chối các mục chuyển hướng trong checkout. Truy vấn gợi ý Git đầu tiên có thể mất thêm thời gian khi Apple chọn bộ công cụ phát triển.

Build CLI bằng `cargo build --locked --release` trên Windows x64, Ubuntu 26.04 LTS x64 hoặc macOS ARM64 native. Chạy `cnl tools workspace` hoặc `cnl tools exec` sau khi khởi tạo Toolchains cho cùng nền tảng. Trên macOS, CLI tìm client tại `~/Library/Application Support/CIRNETLAB/Toolchains/macos-arm64`, trừ khi đã đặt `CIRNET_TOOLCHAINS_ROOT` hoặc `CIRNET_TOOLCHAINS_EXE`.

Lệnh doctor trên macOS kiểm tra Apple Clang qua Xcode hoặc Xcode Command Line Tools. Dùng Bash hoặc bản PowerShell đã cài trên macOS. WSL, CMD và trình khởi chạy toàn bộ hệ thống yêu cầu Windows. CI của CLI chạy kiểm tra native theo nền tảng. CI của Toolchains chạy tích hợp đầu cuối với revision CLI đã ghim.

## Build và chạy

Đặt [bảy checkout mã nguồn](../../README.md#3-prepare-the-source-code) cạnh nhau. Dùng Windows x64, PowerShell 7.4+, công cụ Visual Studio 2022 C++ x64 và Windows SDK, CMake, Git, Rust 1.99.1 và Node 26 có npm. Trong checkout CLI, build bằng Cargo và đọc đường dẫn executable từ đầu ra của Cargo. Cách này dùng đúng thư mục đích đã cấu hình. Thêm `--release` vào cùng lệnh để build bản tối ưu hóa.

Đặt `$reviewedNhspiceDirectory` thành đường dẫn gói NHSPICE Windows x64 đã giải nén và `$reviewedNhspiceSha256` thành SHA-256 đã kiểm chứng của tệp `manifest.json` trong gói. Xem [hướng dẫn ứng viên native của Remote](https://github.com/cirnetlab/cirnet-remote/blob/master/docs/vi/operations/native-candidate.md).

```powershell
$cnl = cargo build --locked --bin cnl --message-format=json |
    ForEach-Object { $_ | ConvertFrom-Json } |
    Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'cnl' -and $_.executable } |
    Select-Object -ExpandProperty executable -Last 1
if ($LASTEXITCODE -ne 0 -or !$cnl) { throw 'Bản dựng cnl chưa hoàn tất.' }

& $cnl doctor
& $cnl setup
& $cnl build --all --nhspice-package $reviewedNhspiceDirectory --nhspice-manifest-sha256 $reviewedNhspiceSha256
& $cnl run --desktop interface --mode packaged --initialize-db
& $cnl status
& $cnl stop
```

Cargo build CLI. `cnl build --all` build ứng viên native và chọn receipt của ứng viên cho hồ sơ hiện tại. Dùng `--receipt <đường-dẫn-tuyệt-đối-đến-assembly-result.json>` để dùng lại ứng viên đã kiểm chứng. Cờ `--initialize-db` cho phép chạy migration để tạo cơ sở dữ liệu SQLite mới. Launcher native kiểm tra schema của dữ liệu hiện có. Để chạy mô phỏng, hồ sơ phát triển dùng Hardware cùng worker NHSPICE đã kiểm chứng qua CSEP. Để cấu hình PostgreSQL riêng, xem [hướng dẫn triển khai Remote](https://github.com/cirnetlab/cirnet-remote/tree/master/docs/vi/operations).

CLI tìm workspace từ thư mục hiện hành, sau đó từ các thư mục cha của executable. Khi executable được cài bên ngoài workspace, dùng `--workspace <thư-mục>` hoặc đặt `CNL_WORKSPACE`. Artifact và SQLite mặc định nằm trong thư mục riêng theo workspace dưới `%LOCALAPPDATA%\CIRNETLAB`. Dùng `--state-dir <thư-mục-tuyệt-đối-nằm-ngoài-repo>` và `--profile <tên>` để chọn trạng thái cách ly. Chọn đường dẫn ngoài repo ngắn hơn nếu MSVC không mở được tệp build nằm quá sâu. Dùng `cnl env set --port 8000 --hardware-port 50051 --dev-port 5173` để đổi cổng của hồ sơ.

## Terminal tương tác

Chạy `cnl` hoặc `cnl tui` trong terminal. Dùng `--lang vi` để chọn tiếng Việt hoặc đặt `NO_COLOR=1` để tắt màu. Dùng phím mũi tên để chọn lệnh, `/` để tìm, `:` để nhập và Tab để duyệt gợi ý. Dùng Ctrl+R để xem lịch sử, Page Up và Page Down để cuộn kết quả và Ctrl+F để tìm nội dung. Trình nhập hỗ trợ chọn văn bản Unicode, hoàn tác, làm lại và clipboard Windows. Esc hủy lệnh có thể hủy. Dùng `cnl stop` để dừng dịch vụ native và Vite.

## Phát triển và kiểm chứng

Khi chọn một mục trong menu, terminal mở ô nhập mới với lệnh cơ bản. Các thao tác đề xuất nằm trong danh sách gợi ý. Nhấn F8 để đổi giữa tiếng Anh và tiếng Việt ngay khi đang nhập. Xem [tham chiếu lệnh](commands.md#terminal-tương-tác) để biết cách dùng lịch sử và gợi ý lệnh native. Terminal chuyển thể [menu CNR](https://github.com/cirnetlab/cirnet-rules/tree/646afa38516bbfd276b0aecb7a138ab427df5fa9/src/cli/menu) theo giấy phép GPL-3.0.

Dùng `cnl run --desktop interface --initialize-db` để phục vụ mã Interface đang làm việc qua Vite, với proxy API và WebSocket hiện có. Chọn cổng phát triển khác khi cổng mặc định đang được dùng. CLI kiểm tra HTTP, trang Interface và tuyến WebSocket có xác thực trước khi mở trình duyệt. Launcher native cho phép origin loopback của Vite theo cổng đã chọn. Khi đổi ứng viên, CLI lưu cache đã kiểm chứng trước đó trong thư mục `.runtime/` do Git bỏ qua. Cần kiểm tra các nội dung cache không nhận diện được.

Chạy `cnl setup --browser` để cài Chromium tương ứng với ứng viên đã chọn. Chạy `cnl verify` để kiểm tra bản cài, API, lưu trữ, Stop an toàn và trình duyệt. Dùng `--browser-cache <đường-dẫn>` để dùng lại Chromium phù hợp đã cài. Kết quả báo rõ phạm vi kiểm tra khi thiếu cache trình duyệt. `cnl run`, `cnl dev` và `cnl verify` nhận `--receipt <đường-dẫn-assembly-result.json>` để chọn ứng viên đã build.

Dùng `cnl build --repo <khóa>` và `cnl verify --repo <khóa>` để chạy theo phạm vi. Các khóa gồm `cli`, `contracts`, `database`, `hardware`, `remote`, `interface` và `embedded`. Interface cần SDK được sinh cùng OpenAPI của Remote. Kiểm chứng Embedded cần bộ Icarus đã chốt và môi trường Python mô tả trong Embedded Hardware, thông qua `--fpga-toolchain` và tùy chọn `CNL_VERIFICATION_PYTHON`. Embedded chạy riêng với ứng dụng native.

Dùng `cnl repos discover` hoặc `cnl repos status` để kiểm tra các repo. Clone và update yêu cầu chỉ định repo. Update yêu cầu nhánh sạch và trỏ tới origin CIRNETLAB tương ứng. Dùng `--json` để nhận báo cáo có cấu trúc.

Phiên bản phát triển hiện tại là `0.3.0-dev.1`. [Changelog](../../CHANGELOG.md)
