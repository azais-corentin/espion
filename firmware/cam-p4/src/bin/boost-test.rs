//! espion-cam's boost under host control (`host/espion-bringup boost`), for the first-board checks of its
//! supply. Suspends FW-6 for `BST_EN` on USB power: never an image for the field.

#![no_std]
#![no_main]

use embassy_executor::Spawner;

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    cam_p4::boost_test(spawner).await
}
