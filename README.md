# Zalo GPUI

Ứng dụng Zalo **không chính thức** cho Windows, viết bằng Rust và [GPUI](https://www.gpui.rs/). Nhẹ, nhanh, một tệp `.exe` duy nhất, không cần Electron hay trình duyệt.

*An unofficial, lightweight Zalo desktop client for Windows, written in Rust with GPUI. Single `.exe`, no Electron.*

> ⚠️ Đây **không phải** sản phẩm của Zalo hay VNG và không liên quan đến họ. Ứng dụng nói chuyện với máy chủ Zalo bằng giao thức không công khai, nên có thể hỏng bất cứ lúc nào khi Zalo thay đổi, và tài khoản của bạn có thể bị Zalo hạn chế. Bạn tự chịu rủi ro khi dùng.

## Tính năng

- **Đăng nhập** bằng mã QR. Phiên được lưu, lần sau mở là vào ngay.
- **Tin nhắn**: trả lời, chuyển tiếp, thu hồi, thả cảm xúc (xem ai đã thả), tìm trong cuộc trò chuyện, lấy lại tin nhắn bị lỡ khi tắt máy.
- **Ảnh, video, tệp**: gửi nhiều ảnh thành lưới, phóng to ảnh, video phát ngay trong cửa sổ, gửi cả thư mục, tải tệp có tiếp tục khi bị ngắt, dán ảnh chụp màn hình.
- **Tin nhắn thoại**, **sticker** (tất cả các bộ), lời mời kết bạn, nhóm.
- **Emoji như Discord**: gõ `:sob:` là thành 😭, gõ `:wo` sẽ có gợi ý, Tab hoặc Enter để chọn. Bảng emoji có đủ gần 1900 cái, tìm theo tên, nhảy theo nhóm.
- **Khối code** ```` ```rs ````, ```` ```js ````, ```` ```lua ````… có tô màu cú pháp. Trong ô nhập, khi đang viết code thì Enter sẽ xuống dòng, còn Ctrl+Enter mới gửi.
- **Đọc tệp Markdown** ngay trong ứng dụng, và xem trước dòng đầu của tệp văn bản.
- Ghim, ẩn, lưu trữ cuộc trò chuyện, tắt thông báo theo thời gian.
- Thông báo riêng, biểu tượng ở khay hệ thống, **số tin chưa đọc** hiện trên biểu tượng.
- Giao diện sáng/tối, đổi cỡ chữ, phóng to bằng `Ctrl +` / `Ctrl −` / `Ctrl 0`.
- Tự cập nhật từ mục [Releases](../../releases).

## Cài đặt

1. Tải `zalo-gpui.exe` ở [bản mới nhất](../../releases/latest).
2. Chạy tệp đó. Nếu Windows SmartScreen chặn (vì tệp chưa được ký), bấm **More info → Run anyway**.
3. Quét mã QR bằng Zalo trên điện thoại.

Cần Windows 10 hoặc 11, bản 64-bit.

Lưu ý: Zalo chỉ cho mỗi tài khoản **một** phiên trên máy tính. Đăng nhập ở đây có thể đăng xuất phiên Zalo đang mở trên một máy tính khác, và ngược lại.

### Dữ liệu và quyền riêng tư

- Tin nhắn và phiên đăng nhập chỉ lưu trên máy bạn, trong `%LOCALAPPDATA%\zalo-gpui`. Xoá thư mục này là xoá sạch.
- Ứng dụng chỉ kết nối tới máy chủ của Zalo, và tới GitHub để kiểm tra bản cập nhật.
- Tệp nhật ký không ghi nội dung tin nhắn, cookie hay token.

## Tự build

Cần có [Rust](https://rustup.rs/) (phiên bản được ghim trong `rust-toolchain.toml` sẽ tự được cài) và Visual Studio Build Tools (gồm MSVC và Windows SDK).

```sh
cargo build --release -p zalo-desktop   # tạo target/release/zalo-gpui.exe
cargo test                              # chạy test
```

Bản build `release` dùng LTO nên mất vài phút. Khi phát triển, dùng `--profile fast` sẽ nhanh hơn.

Cấu trúc thư mục:

| Thư mục | Nội dung |
|---|---|
| `crates/core` | Giao thức Zalo, mã hoá, kết nối websocket, đồng bộ, lưu trữ. Không có giao diện. |
| `crates/desktop` | Giao diện GPUI cho Windows. |
| `vendor/gpui-pre-windows` | Bản sửa nhỏ của nền tảng Windows trong GPUI: không vẽ lại khi không có gì thay đổi. Giấy phép Apache-2.0. |

## Giấy phép

[MIT](LICENSE): ai cũng được dùng, sửa và phân phối lại, kể cả cho mục đích thương mại, miễn là giữ lại thông báo bản quyền. Thư mục `vendor/gpui-pre-windows` giữ giấy phép Apache-2.0 gốc của nó.

"Zalo" là thương hiệu của chủ sở hữu tương ứng. Tên này chỉ được dùng để nói ứng dụng tương thích với dịch vụ nào.
