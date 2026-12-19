// Test-only fixture. OpenSSL signed the exact bytes emitted by package_windows
// for four synthetic images, each containing its own filename.
const PIN: [u8; 32] = [
    98, 166, 17, 180, 114, 216, 155, 14, 95, 201, 60, 6, 155, 159, 112, 11, 76, 85, 45, 85, 188,
    14, 135, 181, 96, 8, 239, 23, 182, 178, 190, 190,
];
const OPENSSL_SIGNATURE: &str = "a6721e681abf1baebeee0ff2ea56017b3a9be3c212ba5fb895bf95db6440824821fb87eb346685fcbb607f8a4622e92ce01be04b7d44399819a3e84e2f329501";
const GENERATION: &str = "0222554974a6affbf1018e7093e03ae36af15f6db0c15d6d11428e316a299f8e";

fn fixture() -> String {
    include_str!("split-runtime-v1.json").replace("\r\n", "\n")
}
