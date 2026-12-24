//! espion-cam's firmware: the product.

#![no_std]
#![no_main]

use embassy_executor::Spawner;

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    cam_p4::product(spawner).await
}
