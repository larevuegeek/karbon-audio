use super::*;

#[test]
fn keeps_order_and_capacity() {
    let (mut producer, mut consumer) = spsc_queue::<u32>(3);
    assert!(consumer.pop().is_none());
    for value in 0..3 {
        producer.push(value).unwrap();
    }
    assert_eq!(producer.push(9), Err(9), "pleine");
    assert_eq!(consumer.len(), 3);
    assert_eq!(consumer.pop(), Some(0));
    producer.push(3).unwrap();
    assert_eq!((consumer.pop(), consumer.pop(), consumer.pop(), consumer.pop()), (Some(1), Some(2), Some(3), None));
}

#[test]
fn drops_unread_elements() {
    let marker = std::sync::Arc::new(());
    let (mut producer, consumer) = spsc_queue(4);
    producer.push(std::sync::Arc::clone(&marker)).unwrap();
    producer.push(std::sync::Arc::clone(&marker)).unwrap();
    drop((producer, consumer));
    assert_eq!(std::sync::Arc::strong_count(&marker), 1);
}

#[test]
fn transfers_between_threads_without_loss() {
    const COUNT: u64 = 2_000_000;
    let (mut producer, mut consumer) = spsc_queue::<Vec<u64>>(64);
    let writer = std::thread::spawn(move || {
        let mut value = 0;
        while value < COUNT {
            let mut item = vec![value; 3];
            loop {
                match producer.push(item) {
                    Ok(()) => break,
                    Err(back) => {
                        item = back;
                        std::hint::spin_loop();
                    }
                }
            }
            value += 1;
        }
    });
    let mut expected = 0;
    while expected < COUNT {
        match consumer.pop() {
            Some(item) => {
                assert_eq!(item, vec![expected; 3]);
                expected += 1;
            }
            None => std::hint::spin_loop(),
        }
    }
    writer.join().unwrap();
    assert!(consumer.pop().is_none());
}
