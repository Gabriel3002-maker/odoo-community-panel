fn main() {
    let mut message: &str = "Hello, world!";
    println!("{}", message);
    message = "Bay";
    println!("{}", message);

    let mut contable: i32 = 0;
    contable += 1;
    println!("Contable: {}", contable);

    character();
}

fn character() {
    let letra: char = 'a';
    let emoji = '😀';
    let kana: char = 'あ';
    println!("Letra: {}, Emoji: {}, Kana: {}", letra, emoji, kana);
}
