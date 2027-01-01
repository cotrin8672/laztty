import { action, config } from "laztty";
const icon = '<svg viewBox="0 0 24 24"><path fill="currentColor" d="M2 2H22V22H2Z"/></svg>';
const logo = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="12" height="24" fill="#ff0000"/><rect x="12" width="12" height="24" fill="#0000ff"/></svg>';
const green = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNg+M8AAAICAQB7CYF4AAAAAElFTkSuQmCC";
const motion = JSON.stringify({
  v: "5.7.4", w: 24, h: 24, fr: 30, ip: 0, op: 30,
  layers: [{ty: 1, ind: 1, ip: 0, op: 30, st: 0, sw: 12, sh: 24, sc: "#ff0000",
    ks: {o:{a:0,k:100}, a:{a:0,k:[0,0]}, s:{a:0,k:[100,100]}, r:{a:0,k:0},
      p:{a:1,k:[{t:0,s:[0,0],e:[12,0],o:{x:0.33,y:0.33},i:{x:0.67,y:0.67}},{t:30,s:[12,0]}]}}}]
});
config({script:{timeLimit:1000}, sidebar:{width:24, render:()=>(
  <col w="full" h="full">
    <icon size={24} src={icon} color="#ff0000" onPress={()=>action.newTab()} />
    <svg size={24} src={logo}/>
    <image size={24} src={green}/>
    <canvas w={40} h={24}>
      <rect width={10} height={20} color="#ff0000"/>
      <circle cx={16} cy={10} r={5} color="#00ff00"/>
      <line x1={4} y1={22} x2={20} y2={22} strokeWidth={2} color="#ff0000"/>
      <path d="M23 0H32V20H23Z" size={36} color="#0000ff"/>
    </canvas>
    <lottie size={24} src={motion}/>
    <rule thickness={2} color="#00ff00"/>
    <hairline color="#ffffff"/>
    <row cols={2} w={100} onMiddlePress={() => action.copy()}><text>1</text><text>2</text></row>
    <rich>{{text:"ABC",bold:true,underline:true}}</rich>
    <virtualList key="list" count={20} h={60} estimatedRowHeight={20} renderRow={i=><text>{i}</text>} />
  </col>
)}});
